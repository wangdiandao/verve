use std::sync::Arc;

use serde_json::{Map, Value};
use verve_kernel::{ControlEndpoint, LogLevel, ProxyMode};

use crate::merge::{apply_merge_yaml, prepend_list_items};
use crate::{CompileContext, CompileDiagnostic, SandboxLimits, ScriptEngine, StageLog};

/// Pluggable immutable transformation stage inside [`crate::CompilerPipeline`].
pub trait CompilerStage: Send + Sync {
    /// Static identifier for this stage used in logs and diagnostics.
    fn name(&self) -> &'static str;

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

/// Stage 1: applies per-profile declarative Merge YAML (`ctx.profile_merge_yaml`).
#[derive(Debug, Default)]
pub struct ProfileMergeStage;

impl CompilerStage for ProfileMergeStage {
    fn name(&self) -> &'static str {
        "profile-merge"
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let Some(merge_yaml) = ctx.profile_merge_yaml.as_deref() else {
            return Ok(Vec::new());
        };
        if apply_merge_yaml(doc, merge_yaml, self.name())? {
            Ok(vec![StageLog {
                stage: self.name().to_owned(),
                message: "applied profile merge overlay".into(),
            }])
        } else {
            Ok(Vec::new())
        }
    }
}

/// Stage 2: executes per-profile override script (`ctx.profile_script`) via [`ScriptEngine`].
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

/// Stage 3: applies global declarative Merge YAML (`ctx.global_merge_yaml`).
#[derive(Debug, Default)]
pub struct GlobalMergeStage;

impl CompilerStage for GlobalMergeStage {
    fn name(&self) -> &'static str {
        "global-merge"
    }

    fn apply(
        &self,
        ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let Some(merge_yaml) = ctx.global_merge_yaml.as_deref() else {
            return Ok(Vec::new());
        };
        if apply_merge_yaml(doc, merge_yaml, self.name())? {
            Ok(vec![StageLog {
                stage: self.name().to_owned(),
                message: "applied global merge overlay".into(),
            }])
        } else {
            Ok(Vec::new())
        }
    }
}

/// Stage 4: executes global override script (`ctx.global_script`) via [`ScriptEngine`].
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

        let items: Vec<Value> = ctx
            .quick_rules
            .iter()
            .map(|rule| Value::String(rule.clone()))
            .collect();
        let count = items.len();
        prepend_list_items(root_map, "rules", items, self.name())?;

        Ok(vec![StageLog {
            stage: self.name().to_owned(),
            message: format!("prepended {count} quick rule(s)"),
        }])
    }
}

/// Stage 6: injects authoritative runtime listeners, routing mode, log level,
/// local Named Pipe / UDS control endpoint, and TUN toggle.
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
        root_map.insert(
            "mixed-port".into(),
            Value::Number(runtime.mixed_port.into()),
        );
        root_map.insert("allow-lan".into(), Value::Bool(runtime.allow_lan));
        root_map.insert("ipv6".into(), Value::Bool(runtime.ipv6));
        root_map.insert("unified-delay".into(), Value::Bool(runtime.unified_delay));
        root_map.insert(
            "mode".into(),
            Value::String(proxy_mode_str(runtime.mode).into()),
        );
        root_map.insert(
            "log-level".into(),
            Value::String(log_level_str(runtime.log_level).into()),
        );

        if runtime.external_controller.enabled {
            let mut ext = runtime.external_controller.clone();
            ext.normalize_and_validate()
                .map_err(|err| CompileDiagnostic {
                    stage: self.name().into(),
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
            // Strip any TCP external controller, secret, and CORS keys from raw subscriptions
            // so the local Named Pipe / UDS control plane stays default and secure.
            root_map.remove("external-controller");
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

        if runtime.tun_enabled {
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
                        stage: self.name().into(),
                        line: None,
                        column: None,
                        message: "`tun` field must be a YAML mapping".into(),
                    });
                }
            };

            tun_map.insert("enable".into(), Value::Bool(true));
            tun_map.insert("stack".into(), Value::String(runtime.tun.stack.clone()));
            tun_map.insert("auto-route".into(), Value::Bool(runtime.tun.auto_route));
            tun_map.insert("strict-route".into(), Value::Bool(runtime.tun.strict_route));
            tun_map.insert("mtu".into(), Value::Number(runtime.tun.mtu.into()));

            if !runtime.tun.dns_hijack.is_empty() {
                tun_map.insert(
                    "dns-hijack".into(),
                    Value::Array(
                        runtime
                            .tun
                            .dns_hijack
                            .iter()
                            .map(|entry| Value::String(entry.clone()))
                            .collect(),
                    ),
                );
            }

            if !runtime.tun.route_exclude_address.is_empty() {
                tun_map.insert(
                    "route-exclude-address".into(),
                    Value::Array(
                        runtime
                            .tun
                            .route_exclude_address
                            .iter()
                            .map(|entry| Value::String(entry.clone()))
                            .collect(),
                    ),
                );
            }

            if let Some(ref name) = runtime.tun.interface_name {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    tun_map.insert("device".into(), Value::String(trimmed.to_owned()));
                }
            }
        } else if let Some(Value::Object(tun_map)) = root_map.get_mut("tun") {
            tun_map.insert("enable".into(), Value::Bool(false));
        }

        if runtime.dns.enabled {
            apply_dns_override(root_map, &runtime.dns, self.name())?;
        }

        Ok(vec![StageLog {
            stage: self.name().to_owned(),
            message: format!(
                "injected runtime config (mode={}, mixed-port={}, tun={}, dns_override={}, external_controller={})",
                proxy_mode_str(runtime.mode),
                runtime.mixed_port,
                runtime.tun_enabled,
                runtime.dns.enabled,
                runtime.external_controller.enabled
            ),
        }])
    }
}

fn apply_dns_override(
    root_map: &mut Map<String, Value>,
    dns: &verve_config::DnsConfig,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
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
        let parsed: Value = serde_yaml_ng::from_str(stripped).map_err(|err| {
            let loc = err.location();
            CompileDiagnostic {
                stage: stage.to_owned(),
                line: loc.as_ref().map(serde_yaml_ng::Location::line),
                column: loc.as_ref().map(serde_yaml_ng::Location::column),
                message: format!("invalid DNS override YAML: {err}"),
            }
        })?;
        let mut parsed_map = match parsed {
            Value::Object(map) => map,
            _ => {
                return Err(CompileDiagnostic {
                    stage: stage.to_owned(),
                    line: Some(1),
                    column: Some(1),
                    message: "DNS raw YAML override must be a YAML mapping".into(),
                });
            }
        };

        if let Some(dns_section) = parsed_map.remove("dns") {
            if !dns_section.is_object() {
                return Err(CompileDiagnostic {
                    stage: stage.to_owned(),
                    line: None,
                    column: None,
                    message: "`dns` section in raw DNS override YAML must be a mapping".into(),
                });
            }
            root_map.insert("dns".into(), dns_section);
            if let Some(hosts_section) = parsed_map.remove("hosts") {
                if !hosts_section.is_object() {
                    return Err(CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: "`hosts` section in raw DNS override YAML must be a mapping"
                            .into(),
                    });
                }
                root_map.insert("hosts".into(), hosts_section);
            }
        } else {
            parsed_map
                .entry("enable".to_owned())
                .or_insert(Value::Bool(true));
            root_map.insert("dns".into(), Value::Object(parsed_map));
        }
        return Ok(());
    }

    // Curated form mode: synthesize a clean Mihomo `dns` mapping and optional `hosts`.
    let mut dns_map = Map::new();
    dns_map.insert("enable".into(), Value::Bool(true));
    dns_map.insert(
        "enhanced-mode".into(),
        Value::String(dns.enhanced_mode.clone()),
    );
    if dns.enhanced_mode.eq_ignore_ascii_case("fake-ip") {
        if !dns.fake_ip_range.trim().is_empty() {
            dns_map.insert(
                "fake-ip-range".into(),
                Value::String(dns.fake_ip_range.trim().to_owned()),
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
    }
    if !dns.nameserver.is_empty() {
        dns_map.insert("nameserver".into(), string_list_value(&dns.nameserver));
    }
    if !dns.direct_nameserver.is_empty() {
        dns_map.insert(
            "direct-nameserver".into(),
            string_list_value(&dns.direct_nameserver),
        );
    }
    if !dns.fallback.is_empty() {
        dns_map.insert("fallback".into(), string_list_value(&dns.fallback));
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
            logs.extend(output.console_logs.into_iter().map(|message| StageLog {
                stage: stage_name.to_owned(),
                message,
            }));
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
            logs.extend(partial_logs.into_iter().map(|message| StageLog {
                stage: stage_name.to_owned(),
                message,
            }));
            if diag.stage.is_empty() {
                diag.stage = stage_name.to_owned();
            }
            Err(diag)
        }
    }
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
    }
}
