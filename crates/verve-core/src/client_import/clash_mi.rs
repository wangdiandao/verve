//! Parser for Clash Mi (`KaringX/clashmi` live directory / `*.backup.zip`).

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map as JsonMap, Value as JsonValue};
use serde_yaml_ng::{Mapping, Value as YamlValue};
use verve_config::{
    DnsConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS, ProfileSource, SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    ReadContext, extract_dns_yaml, extract_mixed_port_checked, extract_tun_config,
    is_age_encrypted, is_http_url, is_safe_file_name, meaningful_merge, meaningful_script,
    normalize_find_process_mode_opt, normalize_locale_tag, normalize_log_level,
    normalize_theme_mode, parse_bypass_list,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

/// Built-in Clash Mi profile patch sentinel IDs (not backed by files in `profilePatchs/`).
const BUILTIN_PATCH_IDS: [&str; 3] = [
    "",
    "profile_patch_buildin_overwrite",
    "profile_patch_buildin_no_overwrite",
];

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    if client != ImportClient::ClashMi {
        return Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to clash_mi parser",
            client.id()
        )));
    }

    let prefix = detect_clash_mi_prefix(ctx);
    let setting_json = read_prefixed_json_object(ctx, prefix, "setting.json");
    let core_json = read_prefixed_json_object(ctx, prefix, "service_core_setting.json");
    let patchs_json = read_prefixed_json_object(ctx, prefix, "profile_patchs.json");
    let profiles_json = read_prefixed_json_object(ctx, prefix, "profiles.json");

    let mut plan = ClientImportPlan::new(ImportClient::ClashMi, ctx.source_path.clone());

    let patch_store = PatchStore::from_json(patchs_json.as_ref());
    if let Some(global_id) = patch_store.current_id.as_deref() {
        match patch_store.load_patch(ctx, prefix, global_id) {
            Some(LoadedPatch::Yaml(yaml)) => plan.global_merge = Some(yaml),
            Some(LoadedPatch::Js(script)) => plan.global_script = Some(script),
            None => {}
        }
    }

    let default_user_agent = setting_json
        .as_ref()
        .and_then(|s| json_str(s, "user_agent"))
        .map(str::to_owned);

    if let Some(profiles_obj) = profiles_json.as_ref() {
        plan_clash_mi_profiles(
            ctx,
            prefix,
            profiles_obj,
            &patch_store,
            default_user_agent.as_deref(),
            &mut plan,
        );
    }

    if let Some(core_obj) = core_json.as_ref() {
        plan.dns = plan_clash_mi_dns(core_obj, ctx.current);
    }

    if setting_json.is_some() || core_json.is_some() {
        plan.network = Some(plan_clash_mi_network(
            setting_json.as_ref(),
            core_json.as_ref(),
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let prefs = plan_clash_mi_preferences(
            setting_json.as_ref(),
            core_json.as_ref(),
            ctx.current,
            &mut ctx.notes,
        );
        plan.preferences = (!prefs.is_empty()).then_some(prefs);
    }

    let ignored = ignored_clash_mi_settings(ctx, prefix, setting_json.as_ref(), core_json.as_ref());
    if !ignored.is_empty() {
        ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
    }

    Ok(plan)
}

fn detect_clash_mi_prefix(ctx: &ReadContext<'_>) -> &'static str {
    const MARKERS: [&str; 4] = [
        "profiles.json",
        "setting.json",
        "service_core_setting.json",
        "profile_patchs.json",
    ];
    if MARKERS.iter().any(|file| ctx.reader.exists(file)) {
        return "";
    }
    if MARKERS
        .iter()
        .any(|file| ctx.reader.exists(&format!("clashmi/{file}")))
    {
        return "clashmi/";
    }
    ""
}

fn read_prefixed_json_object(
    ctx: &mut ReadContext<'_>,
    prefix: &str,
    rel: &str,
) -> Option<JsonMap<String, JsonValue>> {
    let path = format!("{prefix}{rel}");
    let val = ctx.read_json_value(&path)?;
    match val {
        JsonValue::Object(map) => Some(map),
        _ => {
            ctx.notes.push(ClientImportNote::Unparsable {
                file: path,
                error: "expected a JSON object".into(),
            });
            None
        }
    }
}

fn read_prefixed_file_in_dir(
    ctx: &mut ReadContext<'_>,
    prefix: &str,
    dir: &str,
    file_name: &str,
) -> Option<String> {
    let rel = format!("{prefix}{dir}/{file_name}");
    if !is_safe_file_name(file_name) {
        ctx.notes.push(ClientImportNote::UnreadableFile {
            file: rel,
            error: "unsafe file name".into(),
        });
        return None;
    }
    ctx.read_text(&rel)
}

// -------------------------------------------------------------------------------------------
// profile_patchs.json + profilePatchs/<id>

enum LoadedPatch {
    Yaml(String),
    Js(String),
}

struct PatchMeta {
    kind: String,
}

struct PatchStore {
    current_id: Option<String>,
    entries: HashMap<String, PatchMeta>,
}

impl PatchStore {
    fn from_json(obj: Option<&JsonMap<String, JsonValue>>) -> Self {
        let Some(obj) = obj else {
            return Self {
                current_id: None,
                entries: HashMap::new(),
            };
        };
        let current_id = json_str(obj, "current_id")
            .filter(|id| !is_builtin_patch_id(id))
            .map(str::to_owned);
        let mut entries = HashMap::new();
        if let Some(list) = obj.get("profile_patchs").and_then(JsonValue::as_array) {
            for item in list.iter().filter_map(JsonValue::as_object) {
                if let Some(id) = json_str(item, "id") {
                    let kind = json_str(item, "type")
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_else(|| infer_patch_kind(id));
                    entries.insert(id.to_owned(), PatchMeta { kind });
                }
            }
        }
        Self {
            current_id,
            entries,
        }
    }

    fn load_patch(
        &self,
        ctx: &mut ReadContext<'_>,
        prefix: &str,
        patch_id: &str,
    ) -> Option<LoadedPatch> {
        let id = patch_id.trim();
        if is_builtin_patch_id(id) {
            return None;
        }
        let text = read_prefixed_file_in_dir(ctx, prefix, "profilePatchs", id)?;
        let kind = self
            .entries
            .get(id)
            .map(|m| m.kind.as_str())
            .unwrap_or_else(|| {
                if id.to_ascii_lowercase().ends_with(".js") {
                    "js"
                } else {
                    "yaml"
                }
            });
        if kind == "js" {
            meaningful_script(&text).map(LoadedPatch::Js)
        } else {
            let cleaned = strip_trailing_clash_mi_url_comment(&text);
            meaningful_merge(&cleaned).map(LoadedPatch::Yaml)
        }
    }
}

fn is_builtin_patch_id(id: &str) -> bool {
    BUILTIN_PATCH_IDS.contains(&id.trim())
}

fn infer_patch_kind(id: &str) -> String {
    if id.to_ascii_lowercase().ends_with(".js") {
        "js".into()
    } else {
        "yaml".into()
    }
}

/// Strips Clash Mi's trailing `#url:<url>` metadata comment appended to downloaded YAML patches.
fn strip_trailing_clash_mi_url_comment(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines
        .last()
        .is_some_and(|line| line.trim_start().starts_with("#url:"))
    {
        lines.pop();
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out
    } else {
        text.to_owned()
    }
}

// -------------------------------------------------------------------------------------------
// profiles.json + profiles/<id>

fn plan_clash_mi_profiles(
    ctx: &mut ReadContext<'_>,
    prefix: &str,
    profiles_obj: &JsonMap<String, JsonValue>,
    patch_store: &PatchStore,
    default_user_agent: Option<&str>,
    plan: &mut ClientImportPlan,
) {
    let current_id = json_str(profiles_obj, "current_id");
    let Some(list) = profiles_obj.get("profiles").and_then(JsonValue::as_array) else {
        return;
    };

    let mut existing = ctx.existing_profiles();
    let mut seen_ids = HashSet::new();

    for item in list.iter().filter_map(JsonValue::as_object) {
        let Some(id) = json_str(item, "id") else {
            continue;
        };
        if !seen_ids.insert(id.to_owned()) {
            continue;
        }
        let name = json_str(item, "remark").unwrap_or(id).to_owned();

        if json_str(item, "decrypt_password_age").is_some() {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("Clash Mi profile `{name}` is AGE-encrypted and was skipped"),
            });
            continue;
        }

        let raw_url = json_str(item, "url").map(str::to_owned);
        let remote_url = raw_url
            .as_deref()
            .filter(|u| is_http_url(u))
            .map(str::to_owned);
        if raw_url.is_some() && remote_url.is_none() {
            ctx.notes
                .push(ClientImportNote::LocalProfileSkipped { name });
            continue;
        }
        if let Some(url) = remote_url.as_deref()
            && existing.has_remote_url(url)
        {
            ctx.notes
                .push(ClientImportNote::ProfileAlreadyPresent { name });
            continue;
        }

        let yaml = read_prefixed_file_in_dir(ctx, prefix, "profiles", id);
        if let Some(text) = yaml.as_deref()
            && is_age_encrypted(text)
        {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("Clash Mi profile `{name}` is AGE-encrypted and was skipped"),
            });
            continue;
        }

        match (&yaml, remote_url.is_some()) {
            (None, true) => ctx
                .notes
                .push(ClientImportNote::RemoteProfileNeedsRefresh { name: name.clone() }),
            (None, false) => {
                ctx.notes
                    .push(ClientImportNote::LocalProfileSkipped { name });
                continue;
            }
            (Some(text), false) => {
                if existing.has_local_content(text) {
                    ctx.notes
                        .push(ClientImportNote::ProfileAlreadyPresent { name });
                    continue;
                }
            }
            (Some(_), true) => {}
        }

        // Per-profile patch when non-empty, non-builtin, and different from global current_id.
        let mut merge_yaml = None;
        let mut script = None;
        if let Some(patch_id) = json_str(item, "patch")
            && !is_builtin_patch_id(patch_id)
            && patch_store.current_id.as_deref() != Some(patch_id)
        {
            match patch_store.load_patch(ctx, prefix, patch_id) {
                Some(LoadedPatch::Yaml(yaml)) => merge_yaml = Some(yaml),
                Some(LoadedPatch::Js(js)) => script = Some(js),
                None => {}
            }
        }

        // Note Clash Mi per-profile features without direct Verve equivalents.
        let has_diversion_groups = item
            .get("proxy_groups")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_diversion_rules = item
            .get("rules")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty());
        if has_diversion_groups || has_diversion_rules {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Clash Mi diversion template bindings on profile `{name}` were not imported"
                ),
            });
        }
        let has_profile_delay_override = json_str(item, "delay_test_url").is_some()
            || item
                .get("delay_test_timeout")
                .and_then(json_u64_val)
                .is_some_and(|ms| ms > 0);
        if has_profile_delay_override {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Per-profile latency test overrides on `{name}` are not supported by Verve; global defaults apply"
                ),
            });
        }

        let update_interval_mins = resolve_clash_mi_update_interval_mins(item);
        let user_agent = json_str(item, "user_agent")
            .or(default_user_agent)
            .map(str::to_owned);

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins,
                use_proxy: false,
                user_agent,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };

        let updated_at_unix_secs = item
            .get("update")
            .and_then(parse_json_datetime_unix_secs)
            .filter(|t| *t > 0);

        let usage = extract_clash_mi_usage(item);

        plan.profiles.push(ClientProfilePlan {
            source_id: id.to_owned(),
            name,
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: None,
            updated_at_unix_secs,
            usage,
            current: current_id == Some(id),
        });
    }
}

fn resolve_clash_mi_update_interval_mins(item: &JsonMap<String, JsonValue>) -> Option<u32> {
    let prefer_profile = item
        .get("update_interval_prefer_by_profile")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let interval_secs = item
        .get("update_interval")
        .and_then(json_u64_val)
        .filter(|s| *s > 0);
    let by_profile_secs = item
        .get("update_interval_by_profile")
        .and_then(json_u64_val)
        .filter(|s| *s > 0);

    let chosen_secs = if prefer_profile {
        by_profile_secs.or(interval_secs)
    } else {
        interval_secs.or(by_profile_secs)
    }?;

    // Clash Mi stores `update_interval` in seconds (minimum 60s).
    u32::try_from((chosen_secs / 60).max(1)).ok()
}

fn extract_clash_mi_usage(
    item: &JsonMap<String, JsonValue>,
) -> Option<(u64, u64, Option<u64>, Option<i64>)> {
    let upload = item.get("upload").and_then(json_u64_val).unwrap_or(0);
    let download = item.get("download").and_then(json_u64_val).unwrap_or(0);
    let total = item.get("total").and_then(json_u64_val).filter(|t| *t > 0);
    let expire = item
        .get("expire")
        .and_then(parse_json_datetime_unix_secs)
        .filter(|e| *e > 0);
    if upload == 0 && download == 0 && total.is_none() && expire.is_none() {
        return None;
    }
    Some((upload, download, total, expire))
}

// -------------------------------------------------------------------------------------------
// service_core_setting.json + setting.json

fn plan_clash_mi_dns(
    core: &JsonMap<String, JsonValue>,
    current: &SyncableConfig,
) -> Option<DnsConfig> {
    let dns_obj = core.get("dns").and_then(JsonValue::as_object)?;
    let overwrite = dns_obj
        .get("overwrite")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let enable = dns_obj
        .get("enable")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    if !overwrite || !enable {
        return None;
    }

    let mut dns_map = Mapping::new();
    for (k, v) in dns_obj {
        if matches!(k.as_str(), "overwrite" | "overwrite-nameserver-policy") || v.is_null() {
            continue;
        }
        if k == "fallback-filter"
            && let Some(ff_obj) = v.as_object()
        {
            let mut ff_map = Mapping::new();
            let has_geosite = ff_obj.contains_key("geosite");
            for (fk, fv) in ff_obj {
                if fv.is_null() {
                    continue;
                }
                // Fix upstream Clash Mi typo `domageositein` -> `geosite`.
                let out_key = if fk == "domageositein" {
                    if has_geosite {
                        continue;
                    }
                    "geosite"
                } else {
                    fk.as_str()
                };
                ff_map.insert(YamlValue::from(out_key), json_to_yaml(fv));
            }
            if !ff_map.is_empty() {
                dns_map.insert(
                    YamlValue::from("fallback-filter"),
                    YamlValue::Mapping(ff_map),
                );
            }
            continue;
        }
        dns_map.insert(YamlValue::String(k.clone()), json_to_yaml(v));
    }

    let hosts_map = core
        .get("hosts")
        .and_then(JsonValue::as_object)
        .filter(|h| !h.is_empty())
        .map(json_object_to_yaml_mapping);

    Some(extract_dns_yaml(
        &dns_map,
        hosts_map.as_ref(),
        true,
        &current.dns,
    ))
}

fn plan_clash_mi_network(
    setting: Option<&JsonMap<String, JsonValue>>,
    core: Option<&JsonMap<String, JsonValue>>,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let candidate_port = core
        .and_then(|c| c.get("mixed-port"))
        .and_then(json_u64_val)
        .and_then(|p| u16::try_from(p).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    let sysproxy_on = setting
        .and_then(|s| s.get("auto_set_system_proxy"))
        .and_then(JsonValue::as_bool)
        == Some(true);
    let tun_on = core
        .and_then(|c| c.get("tun"))
        .and_then(JsonValue::as_object)
        .and_then(|t| t.get("enable"))
        .and_then(JsonValue::as_bool)
        == Some(true);
    if sysproxy_on || tun_on {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = setting
        .and_then(|s| s.get("system_proxy_bypass_domain"))
        .and_then(|val| match val {
            JsonValue::Array(arr) => Some(
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            ),
            JsonValue::String(s) => Some(parse_bypass_list(s)),
            _ => None,
        })
        .unwrap_or_else(|| current.system_proxy_bypass.clone());

    let tun = core
        .and_then(|c| c.get("tun"))
        .and_then(JsonValue::as_object)
        .map_or_else(
            || current.tun.clone(),
            |tun_obj| {
                let tun_map = json_object_to_yaml_mapping(tun_obj);
                extract_tun_config(&tun_map, &current.tun, notes)
            },
        );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: core
            .and_then(|c| c.get("allow-lan"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(current.allow_lan),
        ipv6: core
            .and_then(|c| c.get("ipv6"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled: current.sysproxy_guard_enabled,
        sysproxy_guard_interval_secs: current.sysproxy_guard_interval_secs,
        tun,
    }
}

fn plan_clash_mi_preferences(
    setting: Option<&JsonMap<String, JsonValue>>,
    core: Option<&JsonMap<String, JsonValue>>,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan::default();

    if let Some(s) = setting {
        prefs.theme_mode = s
            .get("ui")
            .and_then(JsonValue::as_object)
            .and_then(|ui| json_str(ui, "theme"))
            .and_then(normalize_theme_mode);
        if let Some(lang) = json_str(s, "language_tag") {
            prefs.locale = normalize_locale_tag(lang, notes);
        }
    }

    let log_level = core
        .and_then(|c| json_str(c, "log-level"))
        .and_then(normalize_log_level);
    let unified_delay = core
        .and_then(|c| c.get("unified-delay"))
        .and_then(JsonValue::as_bool);
    let test_url = setting
        .and_then(|s| json_str(s, "delay_test_url"))
        .filter(|url| is_http_url(url));
    let timeout = setting
        .and_then(|s| {
            s.get("delay_test_url_timeout")
                .or_else(|| s.get("delay_test_timeout"))
        })
        .and_then(json_u64_val)
        .filter(|ms| *ms > 0);

    let sniffer_mode = core
        .and_then(|c| c.get("sniffer"))
        .and_then(JsonValue::as_object)
        .and_then(|s| s.get("enable"))
        .and_then(JsonValue::as_bool)
        .map(|on| {
            if on {
                verve_config::SnifferMode::On
            } else {
                verve_config::SnifferMode::Off
            }
        });
    let find_process_mode = core
        .and_then(|c| json_str(c, "find-process-mode"))
        .and_then(normalize_find_process_mode_opt);

    if log_level.is_some()
        || unified_delay.is_some()
        || test_url.is_some()
        || timeout.is_some()
        || sniffer_mode.is_some()
        || find_process_mode.is_some()
    {
        prefs.kernel = Some(ClientKernelPlan {
            log_level: log_level.map_or_else(|| current.log_level.clone(), str::to_owned),
            unified_delay: unified_delay.unwrap_or(current.unified_delay),
            auto_close_connections: current.auto_close_connections,
            default_delay_test_url: test_url
                .map_or_else(|| current.default_delay_test_url.clone(), str::to_owned),
            default_delay_test_timeout_ms: timeout
                .map_or(current.default_delay_test_timeout_ms, |ms| {
                    ms.clamp(MIN_DELAY_TEST_TIMEOUT_MS, MAX_DELAY_TEST_TIMEOUT_MS)
                }),
            sniffer_mode,
            find_process_mode: find_process_mode.map(str::to_owned),
        });
    }

    prefs
}

fn ignored_clash_mi_settings(
    ctx: &ReadContext<'_>,
    prefix: &str,
    setting: Option<&JsonMap<String, JsonValue>>,
    core: Option<&JsonMap<String, JsonValue>>,
) -> Vec<String> {
    let mut ignored = BTreeSet::new();
    if ctx
        .reader
        .exists(&format!("{prefix}diversion_template.json"))
    {
        ignored.insert("diversion_template.json".to_owned());
    }
    if let Some(core_obj) = core
        && core_obj
            .get("extension")
            .and_then(JsonValue::as_object)
            .is_some_and(|ext| !ext.is_empty())
    {
        ignored.insert("service_core_setting.extension".to_owned());
    }
    if let Some(s) = setting {
        if s.get("webdav")
            .and_then(JsonValue::as_object)
            .is_some_and(|dav| json_str(dav, "url").is_some() || json_str(dav, "uri").is_some())
        {
            ignored.insert("webdav".to_owned());
        }
        if s.get("alway_on").and_then(JsonValue::as_bool) == Some(true) {
            ignored.insert("alway_on".to_owned());
        }
        if s.get("auto_connect_after_launch")
            .and_then(JsonValue::as_bool)
            == Some(true)
        {
            ignored.insert("auto_connect_after_launch".to_owned());
        }
    }
    ignored.into_iter().collect()
}

// -------------------------------------------------------------------------------------------
// JSON, YAML, and DateTime helpers

fn json_str<'a>(map: &'a JsonMap<String, JsonValue>, key: &str) -> Option<&'a str> {
    map.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_u64_val(val: &JsonValue) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()))
}

fn parse_json_datetime_unix_secs(val: &JsonValue) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return (n > 0).then_some(if n >= 10_000_000_000 { n / 1_000 } else { n });
    }
    if let Some(n) = val.as_u64() {
        return i64::try_from(n)
            .ok()
            .filter(|v| *v > 0)
            .map(|v| if v >= 10_000_000_000 { v / 1_000 } else { v });
    }
    val.as_str().and_then(parse_dart_datetime_or_date_unix_secs)
}

/// Parses Clash Mi's Dart `DateTime.toString()` (`"YYYY-MM-DD HH:MM:SS.mmm"`), ISO-8601
/// timestamps, or `"YYYY-MM-DD"` date strings (used for `expire`) into Unix seconds.
fn parse_dart_datetime_or_date_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    if let Ok(n) = s.parse::<i64>() {
        return (n > 0).then_some(if n >= 10_000_000_000 { n / 1_000 } else { n });
    }
    if s.len() < 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }

    let mut secs = days_from_civil(year, month, day) * 86_400;
    let rest = &s[10..];
    if rest.is_empty() {
        return Some(secs);
    }
    let rest = rest
        .strip_prefix(' ')
        .or_else(|| rest.strip_prefix('T'))
        .or_else(|| rest.strip_prefix('t'))?;
    if rest.len() < 8 || rest.as_bytes()[2] != b':' || rest.as_bytes()[5] != b':' {
        return None;
    }
    let hour: i64 = rest[0..2].parse().ok()?;
    let min: i64 = rest[3..5].parse().ok()?;
    let sec: i64 = rest[6..8].parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }
    secs += hour * 3_600 + min * 60 + sec;

    let mut tail = &rest[8..];
    if let Some(after_dot) = tail.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        tail = &after_dot[digits..];
    }
    let tail = tail.trim();
    if !tail.is_empty() && !tail.eq_ignore_ascii_case("z") {
        let sign = match tail.as_bytes().first()? {
            b'+' => 1_i64,
            b'-' => -1_i64,
            _ => return None,
        };
        let tz = &tail[1..];
        let (tz_h, tz_m) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        } else if tz.len() == 4 {
            (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
        } else {
            return None;
        };
        secs -= sign * (tz_h * 3_600 + tz_m * 60);
    }
    Some(secs)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn json_object_to_yaml_mapping(obj: &JsonMap<String, JsonValue>) -> Mapping {
    let mut map = Mapping::new();
    for (k, v) in obj {
        map.insert(YamlValue::String(k.clone()), json_to_yaml(v));
    }
    map
}

fn json_to_yaml(val: &JsonValue) -> YamlValue {
    match val {
        JsonValue::Null => YamlValue::Null,
        JsonValue::Bool(b) => YamlValue::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                YamlValue::Number(i.into())
            } else if let Some(u) = n.as_u64() {
                YamlValue::Number(u.into())
            } else if let Some(f) = n.as_f64() {
                YamlValue::Number(f.into())
            } else {
                YamlValue::Null
            }
        }
        JsonValue::String(s) => YamlValue::String(s.clone()),
        JsonValue::Array(arr) => YamlValue::Sequence(arr.iter().map(json_to_yaml).collect()),
        JsonValue::Object(obj) => YamlValue::Mapping(json_object_to_yaml_mapping(obj)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dart_datetime_and_expire_date_parse_to_unix_secs() {
        assert_eq!(
            parse_dart_datetime_or_date_unix_secs("2025-06-01"),
            Some(1_748_736_000)
        );
        assert_eq!(
            parse_dart_datetime_or_date_unix_secs("2025-01-01 12:30:45.678"),
            Some(1_735_734_645)
        );
        assert_eq!(parse_dart_datetime_or_date_unix_secs("not-a-date"), None);
        assert_eq!(parse_dart_datetime_or_date_unix_secs("2026-01-中"), None);
        assert_eq!(
            parse_dart_datetime_or_date_unix_secs("2026-01-02 12:34:中"),
            None
        );
        assert_eq!(
            parse_dart_datetime_or_date_unix_secs("2026-01-02 12:34:56+🚀"),
            None
        );
    }

    #[test]
    fn strip_trailing_url_comment_removes_only_remote_patch_footer() {
        assert_eq!(
            strip_trailing_clash_mi_url_comment("mode: rule\n#url:https://example.com/p.yaml\n"),
            "mode: rule\n"
        );
        assert_eq!(
            strip_trailing_clash_mi_url_comment("mode: rule\n# normal comment\n"),
            "mode: rule\n# normal comment\n"
        );
    }
}
