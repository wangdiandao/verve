use std::net::IpAddr;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use verve_config::{
    DEFAULT_FAKE_IP_FILTERS, DEFAULT_FAKE_IP_RANGE6, DEFAULT_PROXY_SERVER_NAMESERVERS,
    DEFAULT_TUN_DNS_HIJACK, DEFAULT_TUN_MTU, MIN_TUN_MTU, validate_tun_interface_name,
};
use verve_kernel::{ControlEndpoint, LogLevel, ProxyMode};

use crate::merge::{apply_merge_yaml, is_match_rule, parse_yaml_object, prepend_list_items};
use crate::{CompileContext, CompileDiagnostic, SandboxLimits, ScriptEngine, StageLog};

/// Pluggable immutable transformation stage inside [`crate::CompilerPipeline`].
pub trait CompilerStage: Send + Sync {
    /// Static identifier for this stage used in logs and diagnostics.
    fn name(&self) -> &'static str;

    /// Returns `true` for user override stages (Merge / Script). A failing override stage is
    /// skipped by [`crate::CompilerPipeline::compile_report`] instead of aborting the whole
    /// compilation, and its edits to app-controlled fields are reported as ignored.
    fn is_override(&self) -> bool {
        false
    }

    /// Whether report mode needs a copy of the document to undo this override on failure.
    /// Return false only when any error leaves the input unchanged.
    fn needs_rollback_snapshot(&self, _ctx: &CompileContext) -> bool {
        true
    }

    /// Applies this stage's transformation to `doc` using `ctx`.
    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic>;

    /// Applies this stage's transformation to `doc`, appending any logs captured (including
    /// partial script console logs emitted before an error) into `logs`.
    fn apply_with_logs(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
        logs: &mut Vec<StageLog>,
    ) -> Result<(), CompileDiagnostic> {
        let stage_logs = self.apply(ctx, doc)?;
        logs.extend(stage_logs);
        Ok(())
    }
}

/// Stage 3: applies per-profile declarative Merge YAML (`ctx.profile_merge_yaml`).
#[derive(Debug, Default)]
pub struct ProfileMergeStage;

impl CompilerStage for ProfileMergeStage {
    fn name(&self) -> &'static str {
        "profile-merge"
    }

    fn is_override(&self) -> bool {
        true
    }

    fn needs_rollback_snapshot(&self, ctx: &CompileContext) -> bool {
        ctx.profile_merge_yaml
            .as_deref()
            .is_some_and(|yaml| !yaml.trim().is_empty())
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        run_merge_stage(
            self.name(),
            ctx.profile_merge_yaml.as_deref(),
            "applied profile merge overlay",
            doc,
        )
    }
}

/// Stage 4: executes per-profile override script (`ctx.profile_script`) via [`ScriptEngine`].
pub struct ProfileScriptStage {
    engine: Arc<dyn ScriptEngine>,
    limits: SandboxLimits,
}

impl ProfileScriptStage {
    /// Creates a profile script stage backed by `engine` and `limits`.
    pub fn new(engine: Arc<dyn ScriptEngine>, limits: SandboxLimits) -> Self {
        Self { engine, limits }
    }
}

impl CompilerStage for ProfileScriptStage {
    fn name(&self) -> &'static str {
        "profile-script"
    }

    fn is_override(&self) -> bool {
        true
    }

    fn needs_rollback_snapshot(&self, _ctx: &CompileContext) -> bool {
        // run_script_stage replaces the document only after validating the returned mapping.
        false
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let mut logs = Vec::new();
        self.apply_with_logs(ctx, doc, &mut logs)?;
        Ok(logs)
    }

    fn apply_with_logs(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
        logs: &mut Vec<StageLog>,
    ) -> Result<(), CompileDiagnostic> {
        run_script_stage(
            self.name(),
            ctx.profile_script.as_deref(),
            &ctx.profile_name,
            &*self.engine,
            self.limits,
            doc,
            logs,
        )
    }
}

/// Stage 1: applies global declarative Merge YAML (`ctx.global_merge_yaml`).
#[derive(Debug, Default)]
pub struct GlobalMergeStage;

impl CompilerStage for GlobalMergeStage {
    fn name(&self) -> &'static str {
        "global-merge"
    }

    fn is_override(&self) -> bool {
        true
    }

    fn needs_rollback_snapshot(&self, ctx: &CompileContext) -> bool {
        ctx.global_merge_yaml
            .as_deref()
            .is_some_and(|yaml| !yaml.trim().is_empty())
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        run_merge_stage(
            self.name(),
            ctx.global_merge_yaml.as_deref(),
            "applied global merge overlay",
            doc,
        )
    }
}

/// Stage 2: executes global override script (`ctx.global_script`) via [`ScriptEngine`].
pub struct GlobalScriptStage {
    engine: Arc<dyn ScriptEngine>,
    limits: SandboxLimits,
}

impl GlobalScriptStage {
    /// Creates a global script stage backed by `engine` and `limits`.
    pub fn new(engine: Arc<dyn ScriptEngine>, limits: SandboxLimits) -> Self {
        Self { engine, limits }
    }
}

impl CompilerStage for GlobalScriptStage {
    fn name(&self) -> &'static str {
        "global-script"
    }

    fn is_override(&self) -> bool {
        true
    }

    fn needs_rollback_snapshot(&self, _ctx: &CompileContext) -> bool {
        // run_script_stage replaces the document only after validating the returned mapping.
        false
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let mut logs = Vec::new();
        self.apply_with_logs(ctx, doc, &mut logs)?;
        Ok(logs)
    }

    fn apply_with_logs(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
        logs: &mut Vec<StageLog>,
    ) -> Result<(), CompileDiagnostic> {
        run_script_stage(
            self.name(),
            ctx.global_script.as_deref(),
            &ctx.profile_name,
            &*self.engine,
            self.limits,
            doc,
            logs,
        )
    }
}

/// Normalizes and validates a declarative Mihomo quick rule string.
///
/// Trims outer/per-part whitespace, rejects multiline or empty inputs, and ensures at least
/// two non-empty comma-separated segments (for example `DOMAIN,example.com,DIRECT` or `MATCH,PROXY`).
pub fn normalize_quick_rule(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("quick rule must not be empty".into());
    }
    if trimmed.contains(['\r', '\n']) {
        return Err("quick rule must be a single line".into());
    }

    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    if parts.len() < 2 {
        return Err(
            "quick rule must contain at least 2 comma-separated parts (e.g. DOMAIN,example.com,DIRECT)"
                .into(),
        );
    }
    if parts.iter().any(|part| part.is_empty()) {
        return Err("quick rule must not contain empty comma-separated parts".into());
    }

    let mut normalized = Vec::with_capacity(parts.len());
    normalized.push(parts[0].to_ascii_uppercase());
    for part in &parts[1..] {
        normalized.push((*part).to_owned());
    }
    Ok(normalized.join(","))
}

/// Inserts `rule` at the front of `rules` unless an ASCII-case-insensitive duplicate already exists.
///
/// Returns `true` if the rule was inserted, or `false` if it was already present.
pub fn insert_quick_rule_dedup(rules: &mut Vec<String>, rule: String) -> bool {
    if rules
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&rule))
    {
        return false;
    }
    rules.insert(0, rule);
    true
}

/// Stage 5: prepends declarative quick rules (`ctx.quick_rules`) ahead of `doc["rules"]`.
#[derive(Debug, Default)]
pub struct QuickRulesStage;

impl CompilerStage for QuickRulesStage {
    fn name(&self) -> &'static str {
        "quick-rules"
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        if ctx.quick_rules.is_empty() {
            return Ok(Vec::new());
        }

        let root_map = doc.as_object_mut().ok_or_else(|| CompileDiagnostic {
            stage: self.name().into(),
            line: None,
            column: None,
            message: "compiled document root must remain a mapping".into(),
        })?;

        let mut items = Vec::with_capacity(ctx.quick_rules.len());
        let mut logs = Vec::new();
        for raw_rule in &ctx.quick_rules {
            match normalize_quick_rule(raw_rule) {
                Ok(normalized) => {
                    if is_match_rule(&normalized) {
                        logs.push(StageLog::warning(
                            self.name(),
                            format!(
                                "ignored quick rule `{normalized}`: MATCH/FINAL cannot be prepended ahead of profile rules"
                            ),
                        ));
                        continue;
                    }
                    items.push(Value::String(normalized));
                }
                Err(reason) => {
                    logs.push(StageLog::warning(
                        self.name(),
                        format!("ignored malformed quick rule `{raw_rule}`: {reason}"),
                    ));
                }
            }
        }

        let count = items.len();
        if count > 0 {
            prepend_list_items(root_map, "rules", items, self.name())?;
            logs.push(StageLog::info(
                self.name(),
                format!("prepended {count} quick rule(s)"),
            ));
        }

        Ok(logs)
    }
}

/// Legacy Clash/Mihomo listener port keys that conflict with `mixed-port`.
const CONFLICTING_LISTENER_KEYS: [&str; 4] = ["port", "socks-port", "redir-port", "tproxy-port"];

/// Fallback `default-nameserver` list used when TUN requires DNS and the profile omitted it.
const FALLBACK_DEFAULT_NAMESERVERS: [&str; 3] = ["system", "223.5.5.5", "119.29.29.29"];

/// Fallback `nameserver` list used when TUN requires DNS and the profile omitted it.
/// Matches Mihomo `DefaultRawConfig()`: IP-based DoT (`tls://223.5.5.5:853`) avoids extra
/// bootstrap resolution hops.
const FALLBACK_NAMESERVERS: [&str; 2] = ["tls://223.5.5.5:853", "https://doh.pub/dns-query"];

/// Default IPv4 Fake-IP CIDR pool.
const DEFAULT_FAKE_IP_RANGE: &str = "198.18.0.1/16";

/// Stage 6: injects authoritative runtime listeners, routing mode, log level,
/// local Named Pipe / UDS control endpoint, profile persistence, curated DNS overrides,
/// and bulletproof TUN + DNS invariants.
///
/// Running last in the standard pipeline guarantees user merge overlays and JS override
/// scripts cannot silently hijack authoritative control-plane or listener fields.
#[derive(Debug, Default)]
pub struct RuntimeInjectionStage;

impl CompilerStage for RuntimeInjectionStage {
    fn name(&self) -> &'static str {
        "runtime-injection"
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let root_map = doc.as_object_mut().ok_or_else(|| CompileDiagnostic {
            stage: self.name().into(),
            line: None,
            column: None,
            message: "compiled document root must remain a mapping".into(),
        })?;

        let runtime = &ctx.runtime;
        let mut logs = Vec::new();

        // 1. Authoritative listener & bind sanitization: strip legacy listener keys that
        //    would collide with `mixed-port`, and keep `bind-address` consistent with `allow-lan`.
        let mut stripped_listeners = Vec::new();
        for key in CONFLICTING_LISTENER_KEYS {
            if root_map.remove(key).is_some() {
                stripped_listeners.push(key);
            }
        }
        if !stripped_listeners.is_empty() {
            logs.push(StageLog::info(
                self.name(),
                format!(
                    "stripped conflicting legacy listener key(s): {}",
                    stripped_listeners.join(", ")
                ),
            ));
        }

        sanitize_bind_address(root_map, runtime.allow_lan);
        check_listeners_port_collisions(root_map, runtime, self.name(), &mut logs);
        ensure_loopback_skip_auth_prefixes(root_map, self.name(), &mut logs);

        // 2. Authoritative core runtime settings.
        root_map.insert(
            "mixed-port".into(),
            Value::Number(runtime.mixed_port.into()),
        );
        root_map.insert("allow-lan".into(), Value::Bool(runtime.allow_lan));
        root_map.insert("ipv6".into(), Value::Bool(runtime.ipv6));
        root_map.insert("unified-delay".into(), Value::Bool(runtime.unified_delay));
        root_map.insert("tcp-concurrent".into(), Value::Bool(runtime.tcp_concurrent));
        let find_process_mode =
            verve_config::normalize_find_process_mode(&runtime.find_process_mode)
                .unwrap_or_else(|_| verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned());
        root_map.insert("find-process-mode".into(), Value::String(find_process_mode));
        root_map.insert(
            "mode".into(),
            Value::String(proxy_mode_str(runtime.mode).into()),
        );
        root_map.insert(
            "log-level".into(),
            Value::String(log_level_str(runtime.log_level).into()),
        );

        // 3. Persist selected proxy nodes and Fake-IP leases across reloads/restarts
        //    while preserving any other profile flags (e.g. `tracing`).
        ensure_profile_persistence(root_map);

        // 4. Authoritative control-plane endpoints (`external-controller*`, `secret`).
        apply_authoritative_control_plane(root_map, runtime, self.name())?;

        // Dangling proxy-group references and rule policies are repaired afterwards by
        // [`crate::NormalizeStage`], which also reports every fix.

        // 6. Optional curated / raw YAML DNS override and three-state domain sniffer.
        if runtime.dns.enabled {
            apply_dns_override(root_map, &runtime.dns, runtime.ipv6, self.name())?;
        }
        apply_sniffer_injection(
            root_map,
            runtime.effective_sniffer_mode(),
            self.name(),
            &mut logs,
        );

        // 7. Authoritative TUN injection + CVR `use_tun` DNS invariant.
        //    Runs after `apply_dns_override` so TUN always receives a working DNS section
        //    even if `runtime.dns.enabled == false` or raw YAML disabled DNS.
        if runtime.tun_enabled {
            apply_tun_injection(root_map, runtime, self.name())?;
            enforce_tun_dns_invariant(root_map, runtime.ipv6, self.name())?;
        } else {
            match root_map.get_mut("tun") {
                Some(Value::Object(tun_map)) => {
                    tun_map.insert("enable".into(), Value::Bool(false));
                }
                Some(Value::Null) | None => {}
                Some(_) => {
                    root_map.remove("tun");
                    logs.push(StageLog::warning(
                        self.name(),
                        "removed malformed non-mapping `tun` field while TUN is disabled",
                    ));
                }
            }
        }

        logs.push(StageLog::info(self.name(), format!(
                "injected runtime config (mode={}, mixed-port={}, tun={}, dns_override={}, external_controller={})",
                proxy_mode_str(runtime.mode),
                runtime.mixed_port,
                runtime.tun_enabled,
                runtime.dns.enabled,
                runtime.external_controller.enabled
            )));

        Ok(logs)
    }
}

pub(crate) fn is_loopback_bind(addr: &str) -> bool {
    let trimmed = addr.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        };
    }
    false
}

fn ensure_loopback_skip_auth_prefixes(
    root_map: &mut Map<String, Value>,
    stage: &str,
    logs: &mut Vec<StageLog>,
) {
    let has_auth = root_map
        .get("authentication")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty());
    if !has_auth {
        return;
    }

    let prefixes = match root_map.get_mut("skip-auth-prefixes") {
        Some(Value::Array(arr)) => arr,
        _ => {
            root_map.insert("skip-auth-prefixes".into(), Value::Array(Vec::new()));
            match root_map.get_mut("skip-auth-prefixes") {
                Some(Value::Array(arr)) => arr,
                _ => unreachable!("inserted skip-auth-prefixes array"),
            }
        }
    };

    let mut added = Vec::new();
    for required in ["127.0.0.1/8", "::1/128"] {
        let present = prefixes
            .iter()
            .filter_map(Value::as_str)
            .any(|p| p.trim().eq_ignore_ascii_case(required));
        if !present {
            prefixes.push(Value::String(required.to_owned()));
            added.push(required);
        }
    }
    if !added.is_empty() {
        logs.push(StageLog::info(
            stage,
            format!(
                "ensured loopback `skip-auth-prefixes` ({}) because `authentication` is configured",
                added.join(", ")
            ),
        ));
    }
}

fn check_listeners_port_collisions(
    root_map: &mut Map<String, Value>,
    runtime: &crate::RuntimeInjectionConfig,
    stage: &str,
    logs: &mut Vec<StageLog>,
) {
    let ext_port = if runtime.external_controller.enabled {
        runtime
            .external_controller
            .listen_addr
            .trim()
            .parse::<std::net::SocketAddr>()
            .ok()
            .map(|addr| addr.port())
    } else {
        None
    };

    let Some(Value::Array(listeners)) = root_map.get_mut("listeners") else {
        return;
    };

    let mut stripped = Vec::new();
    listeners.retain(|entry| {
        let Some(obj) = entry.as_object() else {
            return true;
        };
        let port = obj.get("port").and_then(|v| {
            v.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u16>().ok()))
        });
        let Some(port) = port else {
            return true;
        };
        let label = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("<unnamed>")
            .to_owned();
        if port == runtime.mixed_port {
            stripped.push(format!("{label} (port {port} collides with mixed-port)"));
            return false;
        }
        if ext_port == Some(port) {
            stripped.push(format!(
                "{label} (port {port} collides with external-controller)"
            ));
            return false;
        }
        true
    });

    if !stripped.is_empty() {
        logs.push(StageLog::warning(
            stage,
            format!(
                "removed conflicting `listeners` entry/entries: {}",
                stripped.join(", ")
            ),
        ));
    }
}

fn default_sniffer_rules_value() -> Value {
    json!({
        "HTTP": {
            "ports": [80, "8080-8880"],
            "override-destination": true
        },
        "TLS": {
            "ports": [443, 8443]
        },
        "QUIC": {
            "ports": [443, 8443]
        }
    })
}

fn fill_default_sniffer_fields(sniffer_map: &mut Map<String, Value>) {
    sniffer_map
        .entry("force-dns-mapping".to_owned())
        .or_insert(Value::Bool(true));
    sniffer_map
        .entry("parse-pure-ip".to_owned())
        .or_insert(Value::Bool(true));
    sniffer_map
        .entry("override-destination".to_owned())
        .or_insert(Value::Bool(true));
    sniffer_map
        .entry("sniff".to_owned())
        .or_insert_with(default_sniffer_rules_value);
    sniffer_map
        .entry("skip-domain".to_owned())
        .or_insert_with(|| json!(verve_config::DEFAULT_SNIFFER_SKIP_DOMAINS));
}

fn apply_sniffer_injection(
    root_map: &mut Map<String, Value>,
    mode: verve_config::SnifferMode,
    stage: &str,
    logs: &mut Vec<StageLog>,
) {
    match mode {
        verve_config::SnifferMode::Auto => match root_map.get("sniffer") {
            Some(Value::Object(_)) => {
                // Respect profile/override-defined `sniffer` mapping untouched.
            }
            None | Some(Value::Null) => {
                let mut sniffer_map = Map::new();
                sniffer_map.insert("enable".into(), Value::Bool(true));
                fill_default_sniffer_fields(&mut sniffer_map);
                root_map.insert("sniffer".into(), Value::Object(sniffer_map));
            }
            Some(_) => {
                let mut sniffer_map = Map::new();
                sniffer_map.insert("enable".into(), Value::Bool(true));
                fill_default_sniffer_fields(&mut sniffer_map);
                root_map.insert("sniffer".into(), Value::Object(sniffer_map));
                logs.push(StageLog::warning(
                    stage,
                    "replaced malformed non-mapping `sniffer` field with default sniffer configuration",
                ));
            }
        },
        verve_config::SnifferMode::On => {
            let replaced_malformed = matches!(
                root_map.get("sniffer"),
                Some(val) if !val.is_object() && !val.is_null()
            );
            let sniffer_map = match root_map.get_mut("sniffer") {
                Some(Value::Object(map)) => map,
                _ => {
                    root_map.insert("sniffer".into(), Value::Object(Map::new()));
                    match root_map.get_mut("sniffer") {
                        Some(Value::Object(map)) => map,
                        _ => unreachable!("inserted sniffer object"),
                    }
                }
            };
            if replaced_malformed {
                logs.push(StageLog::warning(
                    stage,
                    "replaced malformed non-mapping `sniffer` field while sniffer mode is on",
                ));
            }
            sniffer_map.insert("enable".into(), Value::Bool(true));
            fill_default_sniffer_fields(sniffer_map);
        }
        verve_config::SnifferMode::Off => {
            let replaced_malformed = matches!(
                root_map.get("sniffer"),
                Some(val) if !val.is_object() && !val.is_null()
            );
            match root_map.get_mut("sniffer") {
                Some(Value::Object(map)) => {
                    map.insert("enable".into(), Value::Bool(false));
                }
                _ => {
                    let mut sniffer_map = Map::new();
                    sniffer_map.insert("enable".into(), Value::Bool(false));
                    root_map.insert("sniffer".into(), Value::Object(sniffer_map));
                    if replaced_malformed {
                        logs.push(StageLog::warning(
                            stage,
                            "replaced malformed non-mapping `sniffer` field while sniffer mode is off",
                        ));
                    }
                }
            }
        }
    }
}

fn sanitize_bind_address(root_map: &mut Map<String, Value>, allow_lan: bool) {
    let Some(existing) = root_map.get("bind-address").and_then(Value::as_str) else {
        return;
    };

    // With LAN access on, a loopback `bind-address` is repaired (and reported) by
    // [`crate::NormalizeStage`].
    if !allow_lan && !is_loopback_bind(existing) {
        root_map.insert("bind-address".into(), Value::String("127.0.0.1".into()));
    }
}

fn ensure_profile_persistence(root_map: &mut Map<String, Value>) {
    let profile_map = match root_map.get_mut("profile") {
        Some(Value::Object(map)) => map,
        _ => {
            root_map.insert("profile".into(), Value::Object(Map::new()));
            match root_map.get_mut("profile") {
                Some(Value::Object(map)) => map,
                _ => unreachable!("inserted profile object"),
            }
        }
    };
    profile_map.insert("store-selected".into(), Value::Bool(true));
    profile_map.insert("store-fake-ip".into(), Value::Bool(true));
}

fn apply_authoritative_control_plane(
    root_map: &mut Map<String, Value>,
    runtime: &crate::RuntimeInjectionConfig,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    if runtime.external_controller.enabled {
        let mut ext = runtime.external_controller.clone();
        ext.normalize_and_validate()
            .map_err(|err| CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!("invalid external controller configuration: {err}"),
            })?;

        root_map.insert("external-controller".into(), Value::String(ext.listen_addr));
        root_map.insert("secret".into(), Value::String(ext.secret));

        let mut cors_map = Map::new();
        cors_map.insert(
            "allow-origins".into(),
            string_list_value(&ext.cors_allow_origins),
        );
        cors_map.insert(
            "allow-private-network".into(),
            Value::Bool(ext.cors_allow_private_network),
        );
        root_map.insert("external-controller-cors".into(), Value::Object(cors_map));
    } else {
        // Strip any TCP external controller, TLS/DoH/UI, secret, and CORS keys from raw
        // subscriptions or user overrides so the local Named Pipe / UDS control plane stays
        // default and secure.
        root_map.remove("external-controller");
        root_map.remove("external-controller-tls");
        root_map.remove("external-doh-server");
        root_map.remove("external-ui");
        root_map.remove("external-ui-url");
        root_map.remove("external-ui-name");
        root_map.remove("secret");
        root_map.remove("external-controller-cors");
    }

    match &runtime.control_endpoint {
        ControlEndpoint::NamedPipe(pipe) => {
            root_map.remove("external-controller-unix");
            root_map.insert(
                "external-controller-pipe".into(),
                Value::String(pipe.clone()),
            );
        }
        ControlEndpoint::UnixSocket(path) => {
            root_map.remove("external-controller-pipe");
            root_map.insert(
                "external-controller-unix".into(),
                Value::String(path.to_string_lossy().into_owned()),
            );
        }
    }

    Ok(())
}

fn apply_tun_injection(
    root_map: &mut Map<String, Value>,
    runtime: &crate::RuntimeInjectionConfig,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let tun_map = match root_map.get_mut("tun") {
        Some(Value::Object(tun_map)) => tun_map,
        None | Some(Value::Null) => {
            root_map.insert("tun".into(), Value::Object(Map::new()));
            match root_map.get_mut("tun") {
                Some(Value::Object(tun_map)) => tun_map,
                _ => unreachable!("inserted tun object"),
            }
        }
        Some(_) => {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: "`tun` field must be a YAML mapping".into(),
            });
        }
    };

    let stack = if runtime.tun.stack.trim().is_empty() {
        "mips".to_owned()
    } else {
        let normalized = runtime.tun.stack.trim().to_ascii_lowercase();
        if !matches!(normalized.as_str(), "mips" | "system" | "gvisor" | "mixed") {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!(
                    "invalid `tun.stack` `{}`: expected one of \"mips\", \"system\", \"gvisor\", or \"mixed\"",
                    runtime.tun.stack
                ),
            });
        }
        normalized
    };
    let mtu = if runtime.tun.mtu == 0 {
        DEFAULT_TUN_MTU
    } else if runtime.tun.mtu < MIN_TUN_MTU {
        return Err(CompileDiagnostic {
            stage: stage.to_owned(),
            line: None,
            column: None,
            message: format!(
                "invalid `tun.mtu` `{}`: MTU must be at least {MIN_TUN_MTU}",
                runtime.tun.mtu
            ),
        });
    } else {
        runtime.tun.mtu
    };

    tun_map.insert("enable".into(), Value::Bool(true));
    tun_map.insert("stack".into(), Value::String(stack));
    tun_map.insert("auto-route".into(), Value::Bool(runtime.tun.auto_route));
    tun_map.insert(
        "auto-detect-interface".into(),
        Value::Bool(runtime.tun.effective_auto_detect_interface()),
    );
    tun_map.insert("strict-route".into(), Value::Bool(runtime.tun.strict_route));
    tun_map.insert("mtu".into(), Value::Number(mtu.into()));

    if runtime.tun.dns_hijack.is_empty() {
        tun_map.insert("dns-hijack".into(), str_slice_value(DEFAULT_TUN_DNS_HIJACK));
    } else {
        tun_map.insert(
            "dns-hijack".into(),
            string_list_value(&runtime.tun.dns_hijack),
        );
    }

    if !runtime.tun.route_exclude_address.is_empty() {
        tun_map.insert(
            "route-exclude-address".into(),
            string_list_value(&runtime.tun.route_exclude_address),
        );
    }
    if !runtime.tun.exclude_interface.is_empty() {
        tun_map.insert(
            "exclude-interface".into(),
            string_list_value(&runtime.tun.exclude_interface),
        );
    }
    if !runtime.tun.include_interface.is_empty() {
        tun_map.insert(
            "include-interface".into(),
            string_list_value(&runtime.tun.include_interface),
        );
    }

    if let Some(ref name) = runtime.tun.interface_name {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            validate_tun_interface_name(trimmed).map_err(|err| CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: err.to_string(),
            })?;
            tun_map.insert("device".into(), Value::String(trimmed.to_owned()));
        }
    }

    Ok(())
}

/// Enforces the Clash Verge Rev `use_tun` DNS invariant whenever `tun.enable == true`:
/// guarantees `dns.enable: true`, `dns.ipv6`, `fake-ip` (unless profile explicitly chose
/// `redir-host`), `fake-ip-range`, `fake-ip-range6` (when IPv6 is enabled), NCSI-safe
/// `fake-ip-filter`, and fallback `nameserver` / `default-nameserver` if missing.
fn enforce_tun_dns_invariant(
    root_map: &mut Map<String, Value>,
    ipv6: bool,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let dns_map = match root_map.get_mut("dns") {
        Some(Value::Object(dns_map)) => dns_map,
        None | Some(Value::Null) => {
            root_map.insert("dns".into(), Value::Object(Map::new()));
            match root_map.get_mut("dns") {
                Some(Value::Object(dns_map)) => dns_map,
                _ => unreachable!("inserted dns object"),
            }
        }
        Some(_) => {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: "`dns` field must be a YAML mapping when TUN is enabled".into(),
            });
        }
    };

    dns_map.insert("enable".into(), Value::Bool(true));
    dns_map.insert("ipv6".into(), Value::Bool(ipv6));
    dns_map
        .entry("use-hosts".to_owned())
        .or_insert(Value::Bool(true));
    dns_map
        .entry("use-system-hosts".to_owned())
        .or_insert(Value::Bool(true));
    if ipv6 {
        dns_map
            .entry("ipv6-timeout".to_owned())
            .or_insert_with(|| Value::Number(100.into()));
    }

    let explicit_redir_host = dns_map
        .get("enhanced-mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("redir-host"));

    if !explicit_redir_host {
        dns_map.insert("enhanced-mode".into(), Value::String("fake-ip".into()));

        let has_fake_ip_range = dns_map
            .get("fake-ip-range")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_fake_ip_range {
            dns_map.insert(
                "fake-ip-range".into(),
                Value::String(DEFAULT_FAKE_IP_RANGE.into()),
            );
        }

        if ipv6 {
            let has_fake_ip_range6 = dns_map
                .get("fake-ip-range6")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_fake_ip_range6 {
                dns_map.insert(
                    "fake-ip-range6".into(),
                    Value::String(DEFAULT_FAKE_IP_RANGE6.into()),
                );
            }
        }

        let is_whitelist = dns_map
            .get("fake-ip-filter-mode")
            .and_then(Value::as_str)
            .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("whitelist"));

        // Never inject blacklist defaults into `fake-ip-filter-mode: whitelist` (that would
        // invert Fake-IP behavior). In blacklist/default mode, merge missing NCSI/LAN/NTP/STUN
        // defaults into any existing subscription filter list.
        if !is_whitelist {
            match dns_map.get_mut("fake-ip-filter") {
                Some(Value::Array(items)) => {
                    for required in DEFAULT_FAKE_IP_FILTERS {
                        let exists = items
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|entry| entry.trim().eq_ignore_ascii_case(required));
                        if !exists {
                            items.push(Value::String((*required).to_owned()));
                        }
                    }
                }
                _ => {
                    dns_map.insert(
                        "fake-ip-filter".into(),
                        str_slice_value(DEFAULT_FAKE_IP_FILTERS),
                    );
                }
            }
        }
    }

    let has_nameserver = dns_map
        .get("nameserver")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    if !has_nameserver {
        dns_map.insert("nameserver".into(), str_slice_value(&FALLBACK_NAMESERVERS));
    }

    let has_default_nameserver = dns_map
        .get("default-nameserver")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    if !has_default_nameserver {
        dns_map.insert(
            "default-nameserver".into(),
            str_slice_value(&FALLBACK_DEFAULT_NAMESERVERS),
        );
    }

    Ok(())
}

fn apply_dns_override(
    root_map: &mut Map<String, Value>,
    dns: &verve_config::DnsConfig,
    ipv6: bool,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    // Capture profile-supplied airport-specific DNS overrides before replacing `dns`.
    let preserved_proxy_server_ns = root_map
        .get("dns")
        .and_then(Value::as_object)
        .and_then(|existing| existing.get("proxy-server-nameserver"))
        .filter(|v| v.as_array().is_some_and(|items| !items.is_empty()))
        .cloned();
    let preserved_nameserver_policy = root_map
        .get("dns")
        .and_then(Value::as_object)
        .and_then(|existing| existing.get("nameserver-policy"))
        .filter(|v| v.as_object().is_some_and(|entries| !entries.is_empty()))
        .cloned();

    if dns.mode.eq_ignore_ascii_case("yaml") {
        let stripped = dns
            .raw_yaml
            .strip_prefix('\u{feff}')
            .unwrap_or(&dns.raw_yaml);
        if stripped.trim().is_empty() {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: Some(1),
                column: Some(1),
                message: "DNS raw YAML override must not be empty".into(),
            });
        }
        let mut parsed_map =
            parse_yaml_object(stripped, stage, false)?.ok_or_else(|| CompileDiagnostic {
                stage: stage.to_owned(),
                line: Some(1),
                column: Some(1),
                message: "DNS raw YAML override must not be empty".into(),
            })?;

        // Extract top-level `hosts:` regardless of whether the raw YAML wrapped `dns:` or not.
        if let Some(hosts_section) = parsed_map.remove("hosts") {
            if !hosts_section.is_object() {
                return Err(CompileDiagnostic {
                    stage: stage.to_owned(),
                    line: None,
                    column: None,
                    message: "`hosts` section in raw DNS override YAML must be a mapping".into(),
                });
            }
            root_map.insert("hosts".into(), hosts_section);
        }

        let mut dns_map = if let Some(dns_section) = parsed_map.remove("dns") {
            match dns_section {
                Value::Object(map) => map,
                _ => {
                    return Err(CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: "`dns` section in raw DNS override YAML must be a mapping".into(),
                    });
                }
            }
        } else {
            parsed_map
        };

        dns_map
            .entry("enable".to_owned())
            .or_insert(Value::Bool(true));

        if let Some(proxy_ns) = preserved_proxy_server_ns {
            dns_map
                .entry("proxy-server-nameserver".to_owned())
                .or_insert(proxy_ns);
        }
        // Prevent bootstrap deadlock when `respect-rules: true` is configured without
        // `proxy-server-nameserver`.
        let respect_rules = dns_map
            .get("respect-rules")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let has_proxy_server_ns = dns_map
            .get("proxy-server-nameserver")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
        if respect_rules && !has_proxy_server_ns {
            dns_map.insert(
                "proxy-server-nameserver".into(),
                str_slice_value(DEFAULT_PROXY_SERVER_NAMESERVERS),
            );
        }
        if let Some(policy) = preserved_nameserver_policy {
            dns_map
                .entry("nameserver-policy".to_owned())
                .or_insert(policy);
        }
        dns_map
            .entry("ipv6".to_owned())
            .or_insert(Value::Bool(ipv6));
        if ipv6
            && dns_map
                .get("enhanced-mode")
                .and_then(Value::as_str)
                .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("fake-ip"))
        {
            dns_map
                .entry("fake-ip-range6".to_owned())
                .or_insert_with(|| Value::String(DEFAULT_FAKE_IP_RANGE6.into()));
        }

        root_map.insert("dns".into(), Value::Object(dns_map));
        return Ok(());
    }

    // Curated form mode: merge curated fields into the profile's existing `dns` mapping so
    // provider-supplied optimizations (`prefer-h3`, `cache-algorithm`, `proxy-server-nameserver`,
    // `proxy-server-nameserver-policy`, `nameserver-policy`, etc.) are preserved.
    let enhanced_mode = if dns.enhanced_mode.trim().is_empty() {
        "fake-ip".to_owned()
    } else {
        dns.enhanced_mode.trim().to_owned()
    };

    let mut dns_map = match root_map.remove("dns") {
        Some(Value::Object(existing)) => existing,
        _ => Map::new(),
    };
    dns_map.insert("enable".into(), Value::Bool(true));
    dns_map.insert("ipv6".into(), Value::Bool(ipv6));
    dns_map.insert("use-hosts".into(), Value::Bool(true));
    dns_map
        .entry("use-system-hosts".to_owned())
        .or_insert(Value::Bool(true));
    dns_map.insert("respect-rules".into(), Value::Bool(dns.respect_rules));
    dns_map.insert("enhanced-mode".into(), Value::String(enhanced_mode.clone()));
    if ipv6 {
        dns_map
            .entry("ipv6-timeout".to_owned())
            .or_insert_with(|| Value::Number(100.into()));
    }

    if enhanced_mode.eq_ignore_ascii_case("fake-ip") {
        let fake_ip_range = if dns.fake_ip_range.trim().is_empty() {
            DEFAULT_FAKE_IP_RANGE.to_owned()
        } else {
            dns.fake_ip_range.trim().to_owned()
        };
        dns_map.insert("fake-ip-range".into(), Value::String(fake_ip_range));
        if ipv6 {
            dns_map.insert(
                "fake-ip-range6".into(),
                Value::String(DEFAULT_FAKE_IP_RANGE6.into()),
            );
        }
        if !dns.fake_ip_filter.is_empty() {
            dns_map.insert(
                "fake-ip-filter".into(),
                string_list_value(&dns.fake_ip_filter),
            );
        }
    }

    if !dns.default_nameserver.is_empty() {
        dns_map.insert(
            "default-nameserver".into(),
            string_list_value(&dns.default_nameserver),
        );
    } else if !dns_map
        .get("default-nameserver")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        dns_map.insert(
            "default-nameserver".into(),
            str_slice_value(&FALLBACK_DEFAULT_NAMESERVERS),
        );
    }

    if !dns.nameserver.is_empty() {
        dns_map.insert("nameserver".into(), string_list_value(&dns.nameserver));
    } else if !dns_map
        .get("nameserver")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        dns_map.insert("nameserver".into(), str_slice_value(&FALLBACK_NAMESERVERS));
    }
    if !dns.direct_nameserver.is_empty() {
        dns_map.insert(
            "direct-nameserver".into(),
            string_list_value(&dns.direct_nameserver),
        );
    }

    // Preserve profile-provided `proxy-server-nameserver` when present so airport-specific
    // proxy host resolution continues working; otherwise inject low-latency domestic DoT/DoH
    // defaults (essential whenever `respect-rules: true`).
    if let Some(proxy_ns) = preserved_proxy_server_ns {
        dns_map.insert("proxy-server-nameserver".into(), proxy_ns);
    } else if !dns_map
        .get("proxy-server-nameserver")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        dns_map.insert(
            "proxy-server-nameserver".into(),
            str_slice_value(DEFAULT_PROXY_SERVER_NAMESERVERS),
        );
    }

    if let Some(policy) = preserved_nameserver_policy {
        dns_map.insert("nameserver-policy".into(), policy);
    }

    if !dns.fallback.is_empty() {
        dns_map.insert("fallback".into(), string_list_value(&dns.fallback));
        let mut fallback_filter = Map::new();
        let use_geoip = dns.effective_fallback_filter_geoip();
        fallback_filter.insert("geoip".into(), Value::Bool(use_geoip));
        if use_geoip {
            fallback_filter.insert("geoip-code".into(), Value::String("CN".into()));
        }
        fallback_filter.insert(
            "ipcidr".into(),
            str_slice_value(&["240.0.0.0/4", "0.0.0.0/32"]),
        );
        dns_map.insert("fallback-filter".into(), Value::Object(fallback_filter));
    }

    root_map.insert("dns".into(), Value::Object(dns_map));

    if !dns.hosts.is_empty() {
        let hosts_map = match root_map.get_mut("hosts") {
            Some(Value::Object(existing)) => existing,
            _ => {
                root_map.insert("hosts".into(), Value::Object(Map::new()));
                match root_map.get_mut("hosts") {
                    Some(Value::Object(existing)) => existing,
                    _ => unreachable!("inserted hosts object"),
                }
            }
        };
        for (host, target) in &dns.hosts {
            hosts_map.insert(host.clone(), Value::String(target.clone()));
        }
    }

    Ok(())
}

fn str_slice_value(items: &[&str]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|entry| Value::String((*entry).to_owned()))
            .collect(),
    )
}

fn string_list_value(items: &[String]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|entry| Value::String(entry.clone()))
            .collect(),
    )
}

fn run_script_stage(
    stage_name: &'static str,
    script: Option<&str>,
    profile_name: &str,
    engine: &dyn ScriptEngine,
    limits: SandboxLimits,
    doc: &mut Value,
    logs: &mut Vec<StageLog>,
) -> Result<(), CompileDiagnostic> {
    let Some(script) = script else {
        return Ok(());
    };
    if script.trim().is_empty() {
        return Ok(());
    }

    let input = doc.clone();
    match engine.eval_override_with_logs(script, input, profile_name, limits) {
        Ok(output) => {
            logs.extend(
                output
                    .console_logs
                    .into_iter()
                    .map(|message| console_line_to_stage_log(stage_name, message)),
            );
            if !output.config.is_object() {
                return Err(CompileDiagnostic {
                    stage: stage_name.to_owned(),
                    line: None,
                    column: None,
                    message: "script override must return a configuration mapping".into(),
                });
            }
            *doc = output.config;
            Ok(())
        }
        Err((mut diag, partial_logs)) => {
            logs.extend(
                partial_logs
                    .into_iter()
                    .map(|message| console_line_to_stage_log(stage_name, message)),
            );
            if diag.stage.is_empty() {
                diag.stage = stage_name.to_owned();
            }
            Err(diag)
        }
    }
}

fn console_line_to_stage_log(stage_name: &'static str, message: String) -> StageLog {
    if message.starts_with("[warn] ") {
        StageLog::warning(stage_name, message)
    } else if message.starts_with("[error] ") {
        StageLog::error(stage_name, message)
    } else {
        StageLog::info(stage_name, message)
    }
}

fn run_merge_stage(
    stage_name: &'static str,
    merge_yaml: Option<&str>,
    applied_message: &str,
    doc: &mut Value,
) -> Result<Vec<StageLog>, CompileDiagnostic> {
    let Some(merge_yaml) = merge_yaml else {
        return Ok(Vec::new());
    };
    let Some(outcome) = apply_merge_yaml(doc, merge_yaml, stage_name)? else {
        return Ok(Vec::new());
    };
    let mut logs = vec![StageLog::info(stage_name, applied_message)];
    logs.extend(
        outcome
            .warnings
            .into_iter()
            .map(|message| StageLog::warning(stage_name, message)),
    );
    Ok(logs)
}

fn proxy_mode_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

fn log_level_str(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Warning => "warning",
        LogLevel::Error => "error",
        LogLevel::Silent => "silent",
    }
}
