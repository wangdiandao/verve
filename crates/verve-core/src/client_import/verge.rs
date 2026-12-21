//! Parsers for the Clash Verge family: Clash Verge Rev, Clash Nyanpasu, and original Clash Verge.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_yaml_ng::{Mapping, Value};
use verve_config::{
    DnsConfig, HotkeysConfig, MAX_SUBSCRIPTION_TIMEOUT_SECS, MAX_SYSPROXY_GUARD_INTERVAL_SECS,
    MIN_SUBSCRIPTION_TIMEOUT_SECS, MIN_SYSPROXY_GUARD_INTERVAL_SECS, ProfileSource, SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    HotkeyTarget, ReadContext, apply_hotkey_bindings, build_profile_merge, deep_merge_mappings,
    extract_dns_yaml, extract_hotkey_shortcut, extract_mixed_port_checked, extract_sniffer_mode,
    extract_tun_config, get, get_bool, get_str, get_string_or_number, get_u64, is_http_url,
    meaningful_merge, meaningful_script, normalize_delay_test, normalize_find_process_mode_opt,
    normalize_locale_tag, normalize_log_level, normalize_theme_mode, parse_bypass_list,
    parse_css_color_argb, parse_hex_rgb, parse_mapping, string_list, to_yaml,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

/// UID of CVR's global Merge item (`profiles/Merge.yaml`).
const CVR_GLOBAL_MERGE_UID: &str = "Merge";
/// UID of CVR's global Script item (`profiles/Script.js`).
const CVR_GLOBAL_SCRIPT_UID: &str = "Script";

/// CVR's hotkey function names mapped to Verve hotkey actions.
const CVR_HOTKEY_ACTIONS: [(&str, HotkeyTarget); 3] = [
    ("open_or_close_dashboard", HotkeyTarget::Window),
    ("toggle_system_proxy", HotkeyTarget::SystemProxy),
    ("toggle_tun_mode", HotkeyTarget::Tun),
];

/// Original Clash Verge and Clash Nyanpasu hotkey action names mapped to Verve hotkey actions.
const VERGE_FAMILY_HOTKEY_ACTIONS: [(&str, HotkeyTarget); 4] = [
    ("open_or_close_dashboard", HotkeyTarget::Window),
    ("open_dashboard", HotkeyTarget::Window),
    ("toggle_system_proxy", HotkeyTarget::SystemProxy),
    ("toggle_tun_mode", HotkeyTarget::Tun),
];

/// Merge keys whose sequences prepend items onto the target profile (later merges come first).
const PREPEND_MERGE_KEYS: [&str; 3] = ["prepend-rules", "prepend-proxies", "prepend-proxy-groups"];

/// Merge keys whose sequences append or delete items (later merges extend earlier lists).
const EXTEND_MERGE_KEYS: [&str; 6] = [
    "append-rules",
    "append-proxies",
    "append-proxy-groups",
    "delete-rules",
    "delete-proxies",
    "delete-proxy-groups",
];

/// CVR sequence enhancement kinds and the Merge keys they become.
const SEQUENCE_KINDS: [(&str, &str, &str); 3] = [
    ("rules", "prepend-rules", "append-rules"),
    ("proxies", "prepend-proxies", "append-proxies"),
    ("groups", "prepend-proxy-groups", "append-proxy-groups"),
];

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    match client {
        ImportClient::ClashVergeRev => Ok(read_cvr_plan(ctx)),
        ImportClient::ClashVerge => Ok(read_clash_verge_plan(ctx)),
        ImportClient::ClashNyanpasu => Ok(read_nyanpasu_plan(ctx)),
        _ => Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to verge parser",
            client.id()
        ))),
    }
}

fn read_cvr_plan(ctx: &mut ReadContext<'_>) -> ClientImportPlan {
    let verge = ctx.read_yaml_mapping("verge.yaml").unwrap_or_default();
    let config = ctx.read_yaml_mapping("config.yaml").unwrap_or_default();
    let dns_text = ctx.read_text("dns_config.yaml");
    let profiles_index = ctx.read_yaml_mapping("profiles.yaml");

    let mut plan = ClientImportPlan::new(ImportClient::ClashVergeRev, ctx.source_path.clone());
    if let Some(index) = profiles_index {
        plan_cvr_profiles(ctx, &index, &mut plan);
    }
    plan.dns = dns_text.and_then(|text| plan_cvr_dns(&text, &verge, ctx.current, &mut ctx.notes));
    if !verge.is_empty() || !config.is_empty() {
        plan.network = Some(plan_cvr_network(
            &verge,
            &config,
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let preferences = plan_cvr_preferences(&verge, &config, ctx.current, &mut ctx.notes);
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_verge_keys(&verge);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }
    plan
}

// -------------------------------------------------------------------------------------------
// CVR profiles.yaml

struct CvrItem {
    uid: String,
    kind: String,
    name: String,
    file: String,
    url: Option<String>,
    home: Option<String>,
    updated: Option<i64>,
    extra: Option<Mapping>,
    option: Mapping,
}

fn parse_cvr_items(index: &Mapping) -> Vec<CvrItem> {
    let mut seen = HashSet::new();
    let Some(items) = get(index, "items").and_then(Value::as_sequence) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_mapping)
        .filter_map(|item| {
            let uid = get_str(item, "uid")?.to_owned();
            if !seen.insert(uid.clone()) {
                return None;
            }
            Some(CvrItem {
                kind: get_str(item, "type")
                    .unwrap_or("local")
                    .to_ascii_lowercase(),
                name: get_str(item, "name").unwrap_or(&uid).to_owned(),
                file: get_str(item, "file").unwrap_or_default().to_owned(),
                url: get_str(item, "url").map(str::to_owned),
                home: get_str(item, "home").map(str::to_owned),
                updated: get_u64(item, "updated").and_then(|t| i64::try_from(t).ok()),
                extra: get(item, "extra").and_then(Value::as_mapping).cloned(),
                option: get(item, "option")
                    .and_then(Value::as_mapping)
                    .cloned()
                    .unwrap_or_default(),
                uid,
            })
        })
        .collect()
}

fn plan_cvr_profiles(ctx: &mut ReadContext<'_>, index: &Mapping, plan: &mut ClientImportPlan) {
    let items = parse_cvr_items(index);
    let current_uid = get_str(index, "current");
    let by_uid: BTreeMap<&str, &CvrItem> =
        items.iter().map(|item| (item.uid.as_str(), item)).collect();

    // Global Merge / Script: CVR v1.x uses hardcoded `"Merge"` / `"Script"` UIDs, while CVR v2.x
    // can also specify an ordered top-level `chain` list of merge/script UIDs.
    let mut seen_global = HashSet::new();
    let mut global_merges: Vec<(String, String)> = Vec::new();
    let mut global_scripts: Vec<(String, String)> = Vec::new();

    if let Some(item) = by_uid.get(CVR_GLOBAL_MERGE_UID)
        && seen_global.insert(item.uid.clone())
        && let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
    {
        global_merges.push((item.file.clone(), text));
    }
    if let Some(item) = by_uid.get(CVR_GLOBAL_SCRIPT_UID)
        && seen_global.insert(item.uid.clone())
        && let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
        && let Some(script) = meaningful_script(&text)
    {
        global_scripts.push((item.name.clone(), script));
    }
    let chain_uids = get(index, "chain")
        .and_then(string_list)
        .map(dedup_chain_uids)
        .unwrap_or_default();
    for uid in &chain_uids {
        if !seen_global.insert(uid.clone()) {
            continue;
        }
        let Some(item) = by_uid.get(uid.as_str()) else {
            continue;
        };
        let is_merge =
            item.kind == "merge" || item.file.ends_with(".yaml") || item.file.ends_with(".yml");
        let is_script = item.kind == "script" || item.file.ends_with(".js");
        if is_merge {
            if let Some(text) = ctx.read_file_in_dir("profiles", &item.file) {
                global_merges.push((item.file.clone(), text));
            }
        } else if is_script
            && let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
            && let Some(script) = meaningful_script(&text)
        {
            global_scripts.push((item.name.clone(), script));
        }
    }
    plan.global_merge = combine_merge_chain("Global", &global_merges, &mut ctx.notes);
    plan.global_script = combine_script_chain("Global", &global_scripts, &mut ctx.notes);

    let mut existing = ctx.existing_profiles();

    for item in items
        .iter()
        .filter(|item| matches!(item.kind.as_str(), "remote" | "local"))
    {
        let remote_url = (item.kind == "remote")
            .then(|| item.url.clone())
            .flatten()
            .filter(|url| is_http_url(url));
        if item.kind == "remote" && remote_url.is_none() {
            ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                name: item.name.clone(),
            });
            continue;
        }
        if let Some(url) = remote_url.as_deref()
            && existing.has_remote_url(url)
        {
            ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                name: item.name.clone(),
            });
            continue;
        }

        let yaml = ctx.read_file_in_dir("profiles", &item.file);
        match (&yaml, remote_url.is_some()) {
            (None, true) => ctx.notes.push(ClientImportNote::RemoteProfileNeedsRefresh {
                name: item.name.clone(),
            }),
            (None, false) => {
                ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                    name: item.name.clone(),
                });
                continue;
            }
            (Some(text), false) => {
                if existing.has_local_content(text) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
            }
            (Some(_), true) => {}
        }

        let enhancement = |ctx: &mut ReadContext<'_>, key: &str| -> Option<String> {
            let uid = get_str(&item.option, key)?;
            let target = by_uid.get(uid)?;
            ctx.read_file_in_dir("profiles", &target.file)
        };
        let merge_text = enhancement(ctx, "merge");
        let script = enhancement(ctx, "script").and_then(|text| meaningful_script(&text));
        let mut sequences = Vec::new();
        for (kind, prepend_key, append_key) in SEQUENCE_KINDS {
            if let Some(text) = enhancement(ctx, kind) {
                sequences.push((text, prepend_key, append_key));
            }
        }
        let merge_yaml = build_profile_merge(
            &item.name,
            merge_text.as_deref(),
            &sequences,
            &mut ctx.notes,
        );

        let source = match remote_url {
            Some(url) => {
                let accept_invalid_certs =
                    get_bool(&item.option, "danger_accept_invalid_certs").unwrap_or(false);
                if accept_invalid_certs {
                    ctx.notes.push(ClientImportNote::AcceptInvalidCertsEnabled {
                        name: item.name.clone(),
                    });
                }
                ProfileSource::Remote {
                    url,
                    update_interval_mins: get_u64(&item.option, "update_interval")
                        .and_then(|mins| u32::try_from(mins).ok())
                        .filter(|mins| *mins > 0),
                    use_proxy: get_bool(&item.option, "self_proxy")
                        .or_else(|| get_bool(&item.option, "with_proxy"))
                        .unwrap_or(false),
                    user_agent: get_str(&item.option, "user_agent").map(str::to_owned),
                    timeout_secs: get_u64(&item.option, "timeout_seconds")
                        .filter(|secs| *secs > 0)
                        .map(|secs| {
                            secs.clamp(MIN_SUBSCRIPTION_TIMEOUT_SECS, MAX_SUBSCRIPTION_TIMEOUT_SECS)
                        }),
                    accept_invalid_certs,
                }
            }
            None => ProfileSource::Local,
        };
        let usage = item.extra.as_ref().map(|extra| {
            let total = get_u64(extra, "total").filter(|t| *t > 0);
            let expire = get_u64(extra, "expire")
                .filter(|e| *e > 0)
                .and_then(|e| i64::try_from(e).ok());
            (
                get_u64(extra, "upload").unwrap_or(0),
                get_u64(extra, "download").unwrap_or(0),
                total,
                expire,
            )
        });

        plan.profiles.push(ClientProfilePlan {
            source_id: item.uid.clone(),
            name: item.name.clone(),
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: item.home.clone().filter(|url| is_http_url(url)),
            updated_at_unix_secs: item.updated.filter(|t| *t > 0),
            usage,
            current: current_uid == Some(item.uid.as_str()),
        });
    }
}

// -------------------------------------------------------------------------------------------
// CVR dns_config.yaml

fn plan_cvr_dns(
    text: &str,
    verge: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<DnsConfig> {
    let doc = match parse_mapping(text) {
        Ok(doc) => doc,
        Err(error) => {
            notes.push(ClientImportNote::Unparsable {
                file: "dns_config.yaml".into(),
                error,
            });
            return None;
        }
    };
    let dns_map = get(&doc, "dns").and_then(Value::as_mapping)?;
    // CVR writes `hosts: []` for an empty list; only keep a non-empty mapping.
    let hosts_map = get(&doc, "hosts")
        .and_then(Value::as_mapping)
        .filter(|h| !h.is_empty());
    Some(extract_dns_yaml(
        dns_map,
        hosts_map,
        dns_override_enabled(verge),
        &current.dns,
    ))
}

/// CVR's DNS override switch: `enable_dns_settings`, or since CVR 2.5 the per-profile
/// `profile_dns_settings` entries (the legacy flag may stay `true` after turning them off).
fn dns_override_enabled(verge: &Mapping) -> bool {
    let legacy = get_bool(verge, "enable_dns_settings");
    let entries: Vec<bool> = get(verge, "profile_dns_settings")
        .and_then(Value::as_mapping)
        .map(|entries| {
            entries
                .values()
                .filter_map(|entry| entry.as_mapping()?.get("enabled")?.as_bool())
                .collect()
        })
        .unwrap_or_default();
    match legacy {
        Some(true) if !entries.is_empty() => entries.contains(&true),
        Some(flag) => flag,
        None => entries.contains(&true),
    }
}

// -------------------------------------------------------------------------------------------
// CVR verge.yaml + config.yaml

fn plan_cvr_network(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let cvr_port = get_u64(verge, "verge_mixed_port")
        .or_else(|| get_u64(config, "mixed-port"))
        .and_then(|port| u16::try_from(port).ok());
    let mixed_port = extract_mixed_port_checked(cvr_port, current.mixed_port, port_free, notes);

    if [
        "enable_system_proxy",
        "enable_tun_mode",
        "enable_auto_launch",
    ]
    .into_iter()
    .any(|key| get_bool(verge, key) == Some(true))
    {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = get_str(verge, "system_proxy_bypass")
        .map_or_else(|| current.system_proxy_bypass.clone(), parse_bypass_list);

    let tun = get(config, "tun").and_then(Value::as_mapping).map_or_else(
        || current.tun.clone(),
        |tun_map| extract_tun_config(tun_map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: get_bool(config, "allow-lan").unwrap_or(current.allow_lan),
        ipv6: get_bool(config, "ipv6").unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: get_bool(verge, "use_default_bypass")
            .unwrap_or(current.use_default_bypass),
        sysproxy_guard_enabled: get_bool(verge, "enable_proxy_guard")
            .unwrap_or(current.sysproxy_guard_enabled),
        sysproxy_guard_interval_secs: get_u64(verge, "proxy_guard_duration")
            .filter(|secs| *secs > 0)
            .map_or(current.sysproxy_guard_interval_secs, |secs| {
                secs.clamp(
                    MIN_SYSPROXY_GUARD_INTERVAL_SECS,
                    MAX_SYSPROXY_GUARD_INTERVAL_SECS,
                )
            }),
        tun,
    }
}

fn plan_cvr_preferences(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan {
        theme_mode: get_str(verge, "theme_mode")
            .map(str::to_ascii_lowercase)
            .filter(|mode| matches!(mode.as_str(), "system" | "light" | "dark")),
        ..ClientPreferencesPlan::default()
    };
    if let Some(language) = get_str(verge, "language") {
        prefs.locale = normalize_locale_tag(language, notes);
    }
    prefs.theme_seed_color = get(verge, "theme_setting")
        .and_then(Value::as_mapping)
        .and_then(|theme| get_str(theme, "primary_color"))
        .and_then(parse_hex_rgb)
        .map(|rgb| 0xFF00_0000 | rgb);
    prefs.hotkeys = plan_cvr_hotkeys(verge, current, notes);

    let log_level = get_str(config, "log-level").and_then(normalize_log_level);
    let unified_delay = get_bool(config, "unified-delay");
    let tcp_concurrent = get_bool(config, "tcp-concurrent");
    let auto_close = get_bool(verge, "auto_close_connection");
    let (test_url, timeout) = normalize_delay_test(
        get_str(verge, "default_latency_test"),
        get_u64(verge, "default_latency_timeout"),
    );
    let sniffer_mode = extract_sniffer_mode(config);
    let find_process_mode =
        get_str(config, "find-process-mode").and_then(normalize_find_process_mode_opt);
    if log_level.is_some()
        || unified_delay.is_some()
        || tcp_concurrent.is_some()
        || auto_close.is_some()
        || test_url.is_some()
        || timeout.is_some()
        || sniffer_mode.is_some()
        || find_process_mode.is_some()
    {
        prefs.kernel = Some(ClientKernelPlan {
            log_level: log_level.map_or_else(|| current.log_level.clone(), str::to_owned),
            unified_delay: unified_delay.unwrap_or(current.unified_delay),
            auto_close_connections: auto_close.unwrap_or(current.auto_close_connections),
            default_delay_test_url: test_url
                .map_or_else(|| current.default_delay_test_url.clone(), str::to_owned),
            default_delay_test_timeout_ms: timeout.unwrap_or(current.default_delay_test_timeout_ms),
            tcp_concurrent,
            sniffer_mode,
            find_process_mode: find_process_mode.map(str::to_owned),
        });
    }
    prefs
}

fn plan_cvr_hotkeys(
    verge: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<HotkeysConfig> {
    let enabled = get_bool(verge, "enable_global_hotkey");
    let list = get(verge, "hotkeys").and_then(Value::as_sequence);
    if enabled.is_none() && list.is_none() {
        return None;
    }
    let mut used: HashSet<String> = HashSet::new();
    let mut bindings = Vec::new();
    for entry in list.into_iter().flatten().filter_map(Value::as_str) {
        let mapped = entry.split_once(',').and_then(|(func, key)| {
            let target = CVR_HOTKEY_ACTIONS
                .iter()
                .find(|(name, _)| *name == func.trim())?
                .1;
            Some((target, extract_hotkey_shortcut(key)?))
        });
        let Some((target, key)) = mapped.filter(|(_, key)| !used.contains(key)) else {
            notes.push(ClientImportNote::UnmappedHotkey(entry.to_owned()));
            continue;
        };
        used.insert(key.clone());
        bindings.push((target, key));
    }
    apply_hotkey_bindings(enabled, bindings, current)
}

/// Non-default CVR settings without a Verve equivalent, reported so nothing is dropped silently.
fn ignored_verge_keys(verge: &Mapping) -> Vec<String> {
    const IGNORED: [&str; 12] = [
        "webdav_url",
        "proxy_auto_config",
        "pac_file_content",
        "tray_event",
        "enable_auto_light_weight_mode",
        "enable_tray_speed",
        "enable_auto_delay_detection",
        "startup_script",
        "enable_external_controller",
        "clash_core",
        "web_ui_list",
        "enable_builtin_enhanced",
    ];
    let pac_enabled = get_bool(verge, "proxy_auto_config") == Some(true);
    IGNORED
        .into_iter()
        .filter(|&key| match (key, get(verge, key)) {
            // CVR enables builtin enhanced scripts by default; only flag explicit opt-out.
            ("enable_builtin_enhanced", Some(Value::Bool(on))) => !on,
            // CVR stores a default PAC template even when PAC mode is off; only report it when active.
            ("pac_file_content", Some(Value::String(text))) => {
                pac_enabled && !text.trim().is_empty()
            }
            ("pac_file_content", _) => false,
            (_, Some(Value::Bool(on))) => *on,
            (_, Some(Value::String(text))) => !text.trim().is_empty() && text != "verge-mihomo",
            (_, Some(Value::Sequence(list))) => !list.is_empty(),
            (_, Some(_)) => true,
            (_, None) => false,
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// -------------------------------------------------------------------------------------------
// Original Clash Verge (`zzzgydi/clash-verge` v1.3.x)

fn read_clash_verge_plan(ctx: &mut ReadContext<'_>) -> ClientImportPlan {
    let verge = ctx.read_yaml_mapping("verge.yaml").unwrap_or_default();
    let config = ctx.read_yaml_mapping("config.yaml").unwrap_or_default();
    let profiles_index = ctx.read_yaml_mapping("profiles.yaml");

    let mut plan = ClientImportPlan::new(ImportClient::ClashVerge, ctx.source_path.clone());
    if let Some(index) = profiles_index {
        plan_clash_verge_profiles(ctx, &index, &mut plan);
    }
    plan.dns = plan_inline_dns(&config, None, None, ctx.current);
    if !verge.is_empty() || !config.is_empty() {
        plan.network = Some(plan_clash_verge_network(
            &verge,
            &config,
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let preferences =
            plan_clash_verge_preferences(&verge, &config, ctx.current, &mut ctx.notes);
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_clash_verge_keys(&verge);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }
    plan
}

fn plan_clash_verge_profiles(
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
    plan: &mut ClientImportPlan,
) {
    let items = parse_cvr_items(index);
    let current_uid = get_string_or_number(index, "current");
    let by_uid: BTreeMap<&str, &CvrItem> =
        items.iter().map(|item| (item.uid.as_str(), item)).collect();

    // Global chain: ordered list of `merge` / `script` UIDs.
    let chain_uids = get(index, "chain")
        .and_then(string_list)
        .map(dedup_chain_uids)
        .unwrap_or_default();
    let mut global_merges: Vec<(String, String)> = Vec::new();
    let mut global_scripts: Vec<(String, String)> = Vec::new();
    for uid in &chain_uids {
        let Some(item) = by_uid.get(uid.as_str()) else {
            continue;
        };
        match item.kind.as_str() {
            "merge" => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file) {
                    global_merges.push((item.file.clone(), text));
                }
            }
            "script" => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
                    && let Some(script) = meaningful_script(&text)
                {
                    global_scripts.push((item.name.clone(), script));
                }
            }
            _ => {}
        }
    }
    plan.global_merge = combine_merge_chain("Global", &global_merges, &mut ctx.notes);
    plan.global_script = combine_script_chain("Global", &global_scripts, &mut ctx.notes);

    let mut existing = ctx.existing_profiles();

    for item in items
        .iter()
        .filter(|item| matches!(item.kind.as_str(), "remote" | "local"))
    {
        let remote_url = (item.kind == "remote")
            .then(|| item.url.clone())
            .flatten()
            .filter(|url| is_http_url(url));
        if item.kind == "remote" && remote_url.is_none() {
            ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                name: item.name.clone(),
            });
            continue;
        }
        if let Some(url) = remote_url.as_deref()
            && existing.has_remote_url(url)
        {
            ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                name: item.name.clone(),
            });
            continue;
        }

        let yaml = ctx.read_file_in_dir("profiles", &item.file);
        match (&yaml, remote_url.is_some()) {
            (None, true) => ctx.notes.push(ClientImportNote::RemoteProfileNeedsRefresh {
                name: item.name.clone(),
            }),
            (None, false) => {
                ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                    name: item.name.clone(),
                });
                continue;
            }
            (Some(text), false) => {
                if existing.has_local_content(text) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
            }
            (Some(_), true) => {}
        }

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins: get_u64(&item.option, "update_interval")
                    .and_then(|mins| u32::try_from(mins).ok())
                    .filter(|mins| *mins > 0),
                use_proxy: get_bool(&item.option, "self_proxy")
                    .or_else(|| get_bool(&item.option, "with_proxy"))
                    .unwrap_or(false),
                user_agent: get_str(&item.option, "user_agent").map(str::to_owned),
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };
        let usage = item.extra.as_ref().map(parse_usage);

        plan.profiles.push(ClientProfilePlan {
            source_id: item.uid.clone(),
            name: item.name.clone(),
            source,
            yaml,
            merge_yaml: None,
            script: None,
            web_page_url: None,
            updated_at_unix_secs: item.updated.filter(|t| *t > 0),
            usage,
            current: current_uid.as_deref() == Some(item.uid.as_str()),
        });
    }
}

fn plan_clash_verge_network(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    // Original Clash Verge does not have `verge_mixed_port`; read `mixed-port` from `config.yaml`.
    let candidate_port = get_u64(config, "mixed-port").and_then(|port| u16::try_from(port).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    if [
        "enable_system_proxy",
        "enable_tun_mode",
        "enable_auto_launch",
    ]
    .into_iter()
    .any(|key| get_bool(verge, key) == Some(true))
    {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass =
        extract_bypass(verge).unwrap_or_else(|| current.system_proxy_bypass.clone());

    let tun = get(config, "tun").and_then(Value::as_mapping).map_or_else(
        || current.tun.clone(),
        |tun_map| extract_tun_config(tun_map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: get_bool(config, "allow-lan").unwrap_or(current.allow_lan),
        ipv6: get_bool(config, "ipv6").unwrap_or(current.ipv6),
        system_proxy_bypass,
        // Original Clash Verge does not have `use_default_bypass`.
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled: get_bool(verge, "enable_proxy_guard")
            .unwrap_or(current.sysproxy_guard_enabled),
        sysproxy_guard_interval_secs: get_u64(verge, "proxy_guard_duration")
            .filter(|secs| *secs > 0)
            .map_or(current.sysproxy_guard_interval_secs, |secs| {
                secs.clamp(
                    MIN_SYSPROXY_GUARD_INTERVAL_SECS,
                    MAX_SYSPROXY_GUARD_INTERVAL_SECS,
                )
            }),
        tun,
    }
}

fn plan_clash_verge_preferences(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan {
        theme_mode: get_str(verge, "theme_mode").and_then(normalize_theme_mode),
        ..ClientPreferencesPlan::default()
    };
    if let Some(language) = get_str(verge, "language") {
        prefs.locale = normalize_locale_tag(language, notes);
    }
    prefs.theme_seed_color = get(verge, "theme_setting")
        .and_then(Value::as_mapping)
        .and_then(|theme| get_str(theme, "primary_color"))
        .and_then(parse_css_color_argb);
    // Original Clash Verge has no `enable_global_hotkey` toggle; hotkeys are active when non-empty.
    prefs.hotkeys = plan_verge_family_hotkeys(verge, false, current, notes);

    let log_level = get_str(config, "log-level").and_then(normalize_log_level);
    let unified_delay = get_bool(config, "unified-delay");
    let tcp_concurrent = get_bool(config, "tcp-concurrent");
    let auto_close = get_bool(verge, "auto_close_connection");
    let (test_url, _) = normalize_delay_test(get_str(verge, "default_latency_test"), None);
    let sniffer_mode = extract_sniffer_mode(config);
    let find_process_mode =
        get_str(config, "find-process-mode").and_then(normalize_find_process_mode_opt);
    if log_level.is_some()
        || unified_delay.is_some()
        || tcp_concurrent.is_some()
        || auto_close.is_some()
        || test_url.is_some()
        || sniffer_mode.is_some()
        || find_process_mode.is_some()
    {
        prefs.kernel = Some(ClientKernelPlan {
            log_level: log_level.map_or_else(|| current.log_level.clone(), str::to_owned),
            unified_delay: unified_delay.unwrap_or(current.unified_delay),
            auto_close_connections: auto_close.unwrap_or(current.auto_close_connections),
            default_delay_test_url: test_url
                .map_or_else(|| current.default_delay_test_url.clone(), str::to_owned),
            // Original Clash Verge does not have `default_latency_timeout`.
            default_delay_test_timeout_ms: current.default_delay_test_timeout_ms,
            tcp_concurrent,
            sniffer_mode,
            find_process_mode: find_process_mode.map(str::to_owned),
        });
    }
    prefs
}

fn ignored_clash_verge_keys(verge: &Mapping) -> Vec<String> {
    const IGNORED: [&str; 10] = [
        "webdav_url",
        "proxy_auto_config",
        "pac_file_content",
        "tray_event",
        "startup_script",
        "enable_external_controller",
        "clash_core",
        "web_ui_list",
        "enable_builtin_enhanced",
        "enable_clash_fields",
    ];
    let pac_enabled = get_bool(verge, "proxy_auto_config") == Some(true);
    IGNORED
        .into_iter()
        .filter(|&key| match (key, get(verge, key)) {
            ("enable_builtin_enhanced" | "enable_clash_fields", Some(Value::Bool(on))) => !on,
            ("pac_file_content", Some(Value::String(text))) => {
                pac_enabled && !text.trim().is_empty()
            }
            ("pac_file_content", _) => false,
            ("clash_core", Some(Value::String(text))) => {
                let trimmed = text.trim();
                !trimmed.is_empty()
                    && !matches!(
                        trimmed.to_ascii_lowercase().as_str(),
                        "clash-meta" | "mihomo"
                    )
            }
            (_, Some(Value::Bool(on))) => *on,
            (_, Some(Value::String(text))) => !text.trim().is_empty(),
            (_, Some(Value::Sequence(list))) => !list.is_empty(),
            (_, Some(Value::Mapping(map))) => !map.is_empty(),
            (_, Some(_)) => true,
            (_, None) => false,
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// -------------------------------------------------------------------------------------------
// Clash Nyanpasu (`libnyanpasu/clash-nyanpasu` v1.6.x & v2.0+)

fn read_nyanpasu_plan(ctx: &mut ReadContext<'_>) -> ClientImportPlan {
    let app_file = if ctx.reader.exists("application.yaml") {
        Some("application.yaml")
    } else if ctx.reader.exists("nyanpasu-config.yaml") {
        Some("nyanpasu-config.yaml")
    } else if ctx.reader.exists("verge.yaml") {
        Some("verge.yaml")
    } else {
        None
    };
    let is_v2_app = app_file == Some("application.yaml");

    let clash_file = if ctx.reader.exists("clash-config.yaml") {
        Some("clash-config.yaml")
    } else if ctx.reader.exists("clash-guard-overrides.yaml") {
        Some("clash-guard-overrides.yaml")
    } else if ctx.reader.exists("clash.yaml") {
        Some("clash.yaml")
    } else if ctx.reader.exists("config.yaml") {
        Some("config.yaml")
    } else {
        None
    };

    let app_cfg = app_file
        .and_then(|file| ctx.read_yaml_mapping(file))
        .unwrap_or_default();
    let clash_cfg = clash_file
        .and_then(|file| ctx.read_yaml_mapping(file))
        .unwrap_or_default();
    let profiles_index = ctx.read_yaml_mapping("profiles.yaml");

    let mut plan = ClientImportPlan::new(ImportClient::ClashNyanpasu, ctx.source_path.clone());
    if let Some(index) = profiles_index {
        if is_nyanpasu_v2_profiles(&index, is_v2_app) {
            plan_nyanpasu_v2_profiles(ctx, &index, &mut plan);
        } else {
            plan_nyanpasu_v1_profiles(ctx, &index, &mut plan);
        }
    }

    plan.dns = plan_nyanpasu_dns(&clash_cfg, ctx.current);

    if !app_cfg.is_empty() || !clash_cfg.is_empty() {
        plan.network = Some(plan_nyanpasu_network(
            &app_cfg,
            &clash_cfg,
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let preferences =
            plan_nyanpasu_preferences(&app_cfg, &clash_cfg, ctx.current, &mut ctx.notes);
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_nyanpasu_keys(&app_cfg);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }
    plan
}

fn is_nyanpasu_v2_profiles(index: &Mapping, is_v2_app: bool) -> bool {
    if get(index, "global_transforms").is_some() {
        return true;
    }
    if let Some(items) = get(index, "items").and_then(Value::as_sequence) {
        for item in items.iter().filter_map(Value::as_mapping) {
            if let Some(kind) = get_str(item, "type") {
                match kind.to_ascii_lowercase().as_str() {
                    "config" | "transform" => return true,
                    "remote" | "local" | "merge" | "script" => return false,
                    _ => {}
                }
            }
            if get(item, "type").and_then(Value::as_mapping).is_some() {
                // v1 externally-tagged `{ script: javascript | lua }`.
                return false;
            }
        }
    }
    is_v2_app
}

// --- Nyanpasu v1.x profiles.yaml ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum NyanpasuV1Kind {
    Remote,
    Local,
    Merge,
    ScriptJs,
    ScriptLua,
    ScriptUnsupported(String),
    Other,
}

fn parse_nyanpasu_v1_kind(item: &Mapping) -> NyanpasuV1Kind {
    let Some(raw) = get(item, "type") else {
        return NyanpasuV1Kind::Local;
    };
    if let Some(kind) = raw.as_str() {
        return match kind.trim().to_ascii_lowercase().as_str() {
            "remote" => NyanpasuV1Kind::Remote,
            "local" => NyanpasuV1Kind::Local,
            "merge" => NyanpasuV1Kind::Merge,
            "script" => {
                // Legacy pre-1.6 string `"script"` (or optional `script_type` sibling).
                match get_str(item, "script_type")
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("lua") => NyanpasuV1Kind::ScriptLua,
                    Some("javascript" | "js") | None => NyanpasuV1Kind::ScriptJs,
                    Some(other) => NyanpasuV1Kind::ScriptUnsupported(other.to_owned()),
                }
            }
            _ => NyanpasuV1Kind::Other,
        };
    }
    if let Some(map) = raw.as_mapping()
        && let Some(runtime) = get_str(map, "script")
    {
        return match runtime.to_ascii_lowercase().as_str() {
            "javascript" | "js" => NyanpasuV1Kind::ScriptJs,
            "lua" => NyanpasuV1Kind::ScriptLua,
            other => NyanpasuV1Kind::ScriptUnsupported(other.to_owned()),
        };
    }
    NyanpasuV1Kind::Other
}

struct NyanpasuV1Item {
    uid: String,
    kind: NyanpasuV1Kind,
    name: String,
    file: String,
    url: Option<String>,
    updated: Option<i64>,
    extra: Option<Mapping>,
    option: Mapping,
    chains: Vec<String>,
}

fn parse_nyanpasu_v1_items(index: &Mapping) -> Vec<NyanpasuV1Item> {
    let mut seen = HashSet::new();
    let Some(items) = get(index, "items").and_then(Value::as_sequence) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_mapping)
        .filter_map(|item| {
            let uid = get_string_or_number(item, "uid")?;
            if !seen.insert(uid.clone()) {
                return None;
            }
            let option = get(item, "option")
                .and_then(Value::as_mapping)
                .cloned()
                .unwrap_or_default();
            let chains = get(item, "chains")
                .or_else(|| get(&option, "chains"))
                .and_then(string_list)
                .map(dedup_chain_uids)
                .unwrap_or_default();
            Some(NyanpasuV1Item {
                kind: parse_nyanpasu_v1_kind(item),
                name: get_str(item, "name").unwrap_or(&uid).to_owned(),
                file: get_str(item, "file").unwrap_or_default().to_owned(),
                url: get_str(item, "url").map(str::to_owned),
                updated: get_u64(item, "updated").and_then(|t| i64::try_from(t).ok()),
                extra: get(item, "extra").and_then(Value::as_mapping).cloned(),
                option,
                chains,
                uid,
            })
        })
        .collect()
}

fn collect_nyanpasu_v1_chain(
    ctx: &mut ReadContext<'_>,
    target: &str,
    chain_uids: &[String],
    by_uid: &BTreeMap<&str, &NyanpasuV1Item>,
) -> (Option<String>, Option<String>) {
    let mut merges: Vec<(String, String)> = Vec::new();
    let mut scripts: Vec<(String, String)> = Vec::new();
    for uid in chain_uids {
        let Some(item) = by_uid.get(uid.as_str()) else {
            continue;
        };
        match &item.kind {
            NyanpasuV1Kind::Merge => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file) {
                    merges.push((item.file.clone(), text));
                }
            }
            NyanpasuV1Kind::ScriptJs => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
                    && let Some(script) = meaningful_script(&text)
                {
                    scripts.push((item.name.clone(), script));
                }
            }
            NyanpasuV1Kind::ScriptLua => {
                ctx.notes.push(ClientImportNote::IncompatibleScript {
                    name: item.name.clone(),
                    reason: "Lua scripts are not supported by Verve's JavaScript runtime".into(),
                });
            }
            NyanpasuV1Kind::ScriptUnsupported(runtime) => {
                ctx.notes.push(ClientImportNote::IncompatibleScript {
                    name: item.name.clone(),
                    reason: format!("script runtime `{runtime}` is not supported by Verve"),
                });
            }
            _ => {}
        }
    }
    let merge = combine_merge_chain(target, &merges, &mut ctx.notes);
    let script = combine_script_chain(target, &scripts, &mut ctx.notes);
    (merge, script)
}

fn plan_nyanpasu_v1_profiles(
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
    plan: &mut ClientImportPlan,
) {
    let items = parse_nyanpasu_v1_items(index);
    let current_uid = get_string_or_number(index, "current");
    let by_uid: BTreeMap<&str, &NyanpasuV1Item> =
        items.iter().map(|item| (item.uid.as_str(), item)).collect();

    let global_chain = get(index, "chain")
        .or_else(|| get(index, "chains"))
        .and_then(string_list)
        .map(dedup_chain_uids)
        .unwrap_or_default();
    let (global_merge, global_script) =
        collect_nyanpasu_v1_chain(ctx, "Global", &global_chain, &by_uid);
    plan.global_merge = global_merge;
    plan.global_script = global_script;

    let mut existing = ctx.existing_profiles();

    for item in items
        .iter()
        .filter(|item| matches!(item.kind, NyanpasuV1Kind::Remote | NyanpasuV1Kind::Local))
    {
        let is_remote = item.kind == NyanpasuV1Kind::Remote;
        let remote_url = is_remote
            .then(|| item.url.clone())
            .flatten()
            .filter(|url| is_http_url(url));
        if is_remote && remote_url.is_none() {
            ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                name: item.name.clone(),
            });
            continue;
        }
        if let Some(url) = remote_url.as_deref()
            && existing.has_remote_url(url)
        {
            ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                name: item.name.clone(),
            });
            continue;
        }

        let yaml = ctx.read_file_in_dir("profiles", &item.file);
        match (&yaml, remote_url.is_some()) {
            (None, true) => ctx.notes.push(ClientImportNote::RemoteProfileNeedsRefresh {
                name: item.name.clone(),
            }),
            (None, false) => {
                ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                    name: item.name.clone(),
                });
                continue;
            }
            (Some(text), false) => {
                if existing.has_local_content(text) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
            }
            (Some(_), true) => {}
        }

        let (merge_yaml, script) =
            collect_nyanpasu_v1_chain(ctx, &item.name, &item.chains, &by_uid);

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins: get_u64(&item.option, "update_interval")
                    .and_then(|mins| u32::try_from(mins).ok())
                    .filter(|mins| *mins > 0),
                use_proxy: get_bool(&item.option, "self_proxy")
                    .or_else(|| get_bool(&item.option, "with_proxy"))
                    .unwrap_or(false),
                user_agent: get_str(&item.option, "user_agent").map(str::to_owned),
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };
        let usage = item.extra.as_ref().map(parse_usage);

        plan.profiles.push(ClientProfilePlan {
            source_id: item.uid.clone(),
            name: item.name.clone(),
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: None,
            updated_at_unix_secs: item.updated.filter(|t| *t > 0),
            usage,
            current: current_uid.as_deref() == Some(item.uid.as_str()),
        });
    }
}

// --- Nyanpasu v2.0+ profiles.yaml ---

enum NyanpasuV2TransformKind {
    Overlay,
    ScriptJs,
    ScriptLua,
    ScriptUnsupported(String),
}

struct NyanpasuV2Transform {
    name: String,
    kind: NyanpasuV2TransformKind,
    file: String,
}

enum NyanpasuV2ProfileSource {
    Remote {
        url: Option<String>,
        file: String,
        updated_at: Option<i64>,
        option: Mapping,
        subscription: Option<Mapping>,
    },
    Local {
        file: String,
        updated_at: Option<i64>,
    },
}

struct NyanpasuV2Profile {
    uid: String,
    name: String,
    source: NyanpasuV2ProfileSource,
    transforms: Vec<String>,
}

fn extract_v2_source_file(source: &Mapping) -> Option<String> {
    get(source, "binding")
        .and_then(Value::as_mapping)
        .and_then(|binding| get_str(binding, "file"))
        .or_else(|| get_str(source, "file"))
        .map(str::to_owned)
}

fn collect_nyanpasu_v2_transforms(
    ctx: &mut ReadContext<'_>,
    target: &str,
    transform_uids: &[String],
    transforms_by_uid: &BTreeMap<String, NyanpasuV2Transform>,
) -> (Option<String>, Option<String>) {
    let mut merges: Vec<(String, String)> = Vec::new();
    let mut scripts: Vec<(String, String)> = Vec::new();
    for uid in transform_uids {
        let Some(item) = transforms_by_uid.get(uid) else {
            continue;
        };
        match &item.kind {
            NyanpasuV2TransformKind::Overlay => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file) {
                    merges.push((item.file.clone(), text));
                }
            }
            NyanpasuV2TransformKind::ScriptJs => {
                if let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
                    && let Some(script) = meaningful_script(&text)
                {
                    scripts.push((item.name.clone(), script));
                }
            }
            NyanpasuV2TransformKind::ScriptLua => {
                ctx.notes.push(ClientImportNote::IncompatibleScript {
                    name: item.name.clone(),
                    reason: "Lua scripts are not supported by Verve's JavaScript runtime".into(),
                });
            }
            NyanpasuV2TransformKind::ScriptUnsupported(runtime) => {
                ctx.notes.push(ClientImportNote::IncompatibleScript {
                    name: item.name.clone(),
                    reason: format!("script runtime `{runtime}` is not supported by Verve"),
                });
            }
        }
    }
    let merge = combine_merge_chain(target, &merges, &mut ctx.notes);
    let script = combine_script_chain(target, &scripts, &mut ctx.notes);
    (merge, script)
}

fn plan_nyanpasu_v2_profiles(
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
    plan: &mut ClientImportPlan,
) {
    let current_uid = get_string_or_number(index, "current");
    let mut seen = HashSet::new();
    let mut profiles: Vec<NyanpasuV2Profile> = Vec::new();
    let mut transforms_by_uid: BTreeMap<String, NyanpasuV2Transform> = BTreeMap::new();

    if let Some(items) = get(index, "items").and_then(Value::as_sequence) {
        for item in items.iter().filter_map(Value::as_mapping) {
            let Some(uid) = get_string_or_number(item, "uid") else {
                continue;
            };
            if !seen.insert(uid.clone()) {
                continue;
            }
            let name = get_str(item, "name").unwrap_or(&uid).to_owned();
            let Some(kind) = get_str(item, "type") else {
                continue;
            };
            match kind.to_ascii_lowercase().as_str() {
                "transform" => {
                    let Some(transform) = get(item, "transform").and_then(Value::as_mapping) else {
                        continue;
                    };
                    let Some(t_kind) = get_str(transform, "type") else {
                        continue;
                    };
                    let file = get(transform, "source")
                        .and_then(Value::as_mapping)
                        .and_then(extract_v2_source_file)
                        .or_else(|| get_str(transform, "file").map(str::to_owned))
                        .or_else(|| get_str(item, "file").map(str::to_owned))
                        .unwrap_or_default();
                    let parsed_kind = match t_kind.to_ascii_lowercase().as_str() {
                        "overlay" | "merge" => NyanpasuV2TransformKind::Overlay,
                        "script" => {
                            let runtime = get_str(transform, "runtime").unwrap_or("javascript");
                            match runtime.to_ascii_lowercase().as_str() {
                                "javascript" | "js" => NyanpasuV2TransformKind::ScriptJs,
                                "lua" => NyanpasuV2TransformKind::ScriptLua,
                                other => {
                                    NyanpasuV2TransformKind::ScriptUnsupported(other.to_owned())
                                }
                            }
                        }
                        _ => continue,
                    };
                    transforms_by_uid.insert(
                        uid,
                        NyanpasuV2Transform {
                            name,
                            kind: parsed_kind,
                            file,
                        },
                    );
                }
                "config" => {
                    let Some(cfg) = get(item, "config").and_then(Value::as_mapping) else {
                        continue;
                    };
                    let cfg_type = get_str(cfg, "type").unwrap_or("file");
                    if cfg_type.eq_ignore_ascii_case("composition") {
                        ctx.notes.push(ClientImportNote::PartialMapping {
                            detail: format!(
                                "Nyanpasu composition profile `{name}` cannot be imported as a single YAML profile and was skipped"
                            ),
                        });
                        continue;
                    }
                    if !cfg_type.eq_ignore_ascii_case("file") {
                        continue;
                    }
                    let transforms = get(cfg, "transforms")
                        .and_then(string_list)
                        .map(dedup_chain_uids)
                        .unwrap_or_default();
                    let Some(src) = get(cfg, "source").and_then(Value::as_mapping) else {
                        continue;
                    };
                    let src_type = get_str(src, "type").unwrap_or("local");
                    let source = if src_type.eq_ignore_ascii_case("remote") {
                        NyanpasuV2ProfileSource::Remote {
                            url: get_str(src, "url").map(str::to_owned),
                            file: extract_v2_source_file(src).unwrap_or_default(),
                            updated_at: get_u64(src, "updated_at")
                                .or_else(|| get_u64(src, "updated"))
                                .and_then(|t| i64::try_from(t).ok()),
                            option: get(src, "option")
                                .and_then(Value::as_mapping)
                                .cloned()
                                .unwrap_or_default(),
                            subscription: get(src, "subscription")
                                .or_else(|| get(src, "extra"))
                                .and_then(Value::as_mapping)
                                .cloned(),
                        }
                    } else if src_type.eq_ignore_ascii_case("local") {
                        let binding = get(src, "binding").and_then(Value::as_mapping);
                        NyanpasuV2ProfileSource::Local {
                            file: extract_v2_source_file(src).unwrap_or_default(),
                            updated_at: binding
                                .and_then(|b| get_u64(b, "updated_at"))
                                .or_else(|| get_u64(src, "updated_at"))
                                .and_then(|t| i64::try_from(t).ok()),
                        }
                    } else {
                        continue;
                    };
                    profiles.push(NyanpasuV2Profile {
                        uid,
                        name,
                        source,
                        transforms,
                    });
                }
                _ => {}
            }
        }
    }

    let global_transforms = get(index, "global_transforms")
        .or_else(|| get(index, "chain"))
        .and_then(string_list)
        .map(dedup_chain_uids)
        .unwrap_or_default();
    let (global_merge, global_script) =
        collect_nyanpasu_v2_transforms(ctx, "Global", &global_transforms, &transforms_by_uid);
    plan.global_merge = global_merge;
    plan.global_script = global_script;

    let mut existing = ctx.existing_profiles();

    for profile in profiles {
        match profile.source {
            NyanpasuV2ProfileSource::Remote {
                url,
                file,
                updated_at,
                option,
                subscription,
            } => {
                let remote_url = url.filter(|u| is_http_url(u));
                let Some(url) = remote_url else {
                    ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                        name: profile.name.clone(),
                    });
                    continue;
                };
                if existing.has_remote_url(&url) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: profile.name.clone(),
                    });
                    continue;
                }
                let yaml = ctx.read_file_in_dir("profiles", &file);
                if yaml.is_none() {
                    ctx.notes.push(ClientImportNote::RemoteProfileNeedsRefresh {
                        name: profile.name.clone(),
                    });
                }
                let (merge_yaml, script) = collect_nyanpasu_v2_transforms(
                    ctx,
                    &profile.name,
                    &profile.transforms,
                    &transforms_by_uid,
                );
                let update_interval_mins = get_u64(&option, "update_interval_minutes")
                    .or_else(|| get_u64(&option, "update_interval"))
                    .and_then(|mins| u32::try_from(mins).ok())
                    .filter(|mins| *mins > 0);
                let source = ProfileSource::Remote {
                    url,
                    update_interval_mins,
                    use_proxy: get_bool(&option, "self_proxy").unwrap_or(false),
                    user_agent: get_str(&option, "user_agent").map(str::to_owned),
                    timeout_secs: None,
                    accept_invalid_certs: false,
                };
                let usage = subscription.as_ref().map(parse_usage);
                plan.profiles.push(ClientProfilePlan {
                    source_id: profile.uid.clone(),
                    name: profile.name,
                    source,
                    yaml,
                    merge_yaml,
                    script,
                    web_page_url: None,
                    updated_at_unix_secs: updated_at.filter(|t| *t > 0),
                    usage,
                    current: current_uid.as_deref() == Some(profile.uid.as_str()),
                });
            }
            NyanpasuV2ProfileSource::Local { file, updated_at } => {
                let Some(yaml) = ctx.read_file_in_dir("profiles", &file) else {
                    ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                        name: profile.name.clone(),
                    });
                    continue;
                };
                if existing.has_local_content(&yaml) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: profile.name.clone(),
                    });
                    continue;
                }
                let (merge_yaml, script) = collect_nyanpasu_v2_transforms(
                    ctx,
                    &profile.name,
                    &profile.transforms,
                    &transforms_by_uid,
                );
                plan.profiles.push(ClientProfilePlan {
                    source_id: profile.uid.clone(),
                    name: profile.name,
                    source: ProfileSource::Local,
                    yaml: Some(yaml),
                    merge_yaml,
                    script,
                    web_page_url: None,
                    updated_at_unix_secs: updated_at.filter(|t| *t > 0),
                    usage: None,
                    current: current_uid.as_deref() == Some(profile.uid.as_str()),
                });
            }
        }
    }
}

// --- Nyanpasu v1 + v2 settings (`nyanpasu-config.yaml` / `application.yaml` + clash config) ---

fn plan_nyanpasu_dns(clash_cfg: &Mapping, current: &SyncableConfig) -> Option<DnsConfig> {
    let dns_override =
        get_str(clash_cfg, "dns_control").map(|ctrl| ctrl.eq_ignore_ascii_case("nyanpasu"));
    let hosts_override =
        get_str(clash_cfg, "hosts_control").map(|ctrl| ctrl.eq_ignore_ascii_case("nyanpasu"));
    plan_inline_dns(clash_cfg, dns_override, hosts_override, current)
}

fn plan_nyanpasu_network(
    app_cfg: &Mapping,
    clash_cfg: &Mapping,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let overrides = get(clash_cfg, "overrides").and_then(Value::as_mapping);
    let mixed_port = extract_nyanpasu_mixed_port(
        app_cfg,
        clash_cfg,
        overrides,
        current.mixed_port,
        port_free,
        notes,
    );

    let switch_enabled = [
        get_bool(app_cfg, "enable_system_proxy"),
        get_bool(app_cfg, "enable_tun_mode"),
        get_bool(app_cfg, "enable_auto_launch"),
        get_bool(clash_cfg, "enable_tun_mode"),
    ]
    .into_iter()
    .any(|flag| flag == Some(true));
    if switch_enabled {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass =
        extract_bypass(app_cfg).unwrap_or_else(|| current.system_proxy_bypass.clone());

    let top_tun_stack = get_str(clash_cfg, "tun_stack").or_else(|| get_str(app_cfg, "tun_stack"));
    let mut tun = get(clash_cfg, "tun")
        .and_then(Value::as_mapping)
        .map_or_else(
            || current.tun.clone(),
            |tun_map| {
                // When a top-level `tun_stack` overrides `tun.stack`, strip `stack` here so an
                // unsupported stack value does not emit a duplicate PartialMapping note.
                let mut extracted = if top_tun_stack.is_some() {
                    let mut cloned = tun_map.clone();
                    cloned.remove(Value::from("stack"));
                    extract_tun_config(&cloned, &current.tun, notes)
                } else {
                    extract_tun_config(tun_map, &current.tun, notes)
                };
                if get_bool(tun_map, "auto-route").is_none()
                    && let Some(v) = get_manageable_bool(tun_map, "auto-route")
                {
                    extracted.auto_route = v;
                }
                if get_bool(tun_map, "strict-route").is_none()
                    && let Some(v) = get_manageable_bool(tun_map, "strict-route")
                {
                    extracted.strict_route = v;
                }
                extracted
            },
        );
    if let Some(raw_stack) = top_tun_stack {
        apply_tun_stack(raw_stack, &mut tun, &current.tun.stack, notes);
    }

    let allow_lan = overrides
        .and_then(|m| get_manageable_bool(m, "allow-lan"))
        .or_else(|| get_manageable_bool(clash_cfg, "allow-lan"))
        .unwrap_or(current.allow_lan);
    let ipv6 = overrides
        .and_then(|m| get_manageable_bool(m, "ipv6"))
        .or_else(|| get_manageable_bool(clash_cfg, "ipv6"))
        .unwrap_or(current.ipv6);

    let guard_interval = get_u64(app_cfg, "proxy_guard_interval")
        .or_else(|| get_u64(app_cfg, "proxy_guard_duration"))
        .filter(|secs| *secs > 0)
        .map_or(current.sysproxy_guard_interval_secs, |secs| {
            secs.clamp(
                MIN_SYSPROXY_GUARD_INTERVAL_SECS,
                MAX_SYSPROXY_GUARD_INTERVAL_SECS,
            )
        });

    ClientNetworkPlan {
        mixed_port,
        allow_lan,
        ipv6,
        system_proxy_bypass,
        use_default_bypass: get_bool(app_cfg, "use_default_bypass")
            .unwrap_or(current.use_default_bypass),
        sysproxy_guard_enabled: get_bool(app_cfg, "enable_proxy_guard")
            .unwrap_or(current.sysproxy_guard_enabled),
        sysproxy_guard_interval_secs: guard_interval,
        tun,
    }
}

fn plan_nyanpasu_preferences(
    app_cfg: &Mapping,
    clash_cfg: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let overrides = get(clash_cfg, "overrides").and_then(Value::as_mapping);
    let mut prefs = ClientPreferencesPlan {
        theme_mode: get_str(app_cfg, "theme_mode").and_then(normalize_theme_mode),
        ..ClientPreferencesPlan::default()
    };
    if let Some(language) = get_str(app_cfg, "language") {
        prefs.locale = normalize_locale_tag(language, notes);
    }
    prefs.theme_seed_color = get_str(app_cfg, "theme_color")
        .or_else(|| {
            get(app_cfg, "theme_setting")
                .and_then(Value::as_mapping)
                .and_then(|theme| get_str(theme, "primary_color"))
        })
        .and_then(parse_css_color_argb);
    prefs.hotkeys = plan_verge_family_hotkeys(app_cfg, true, current, notes);

    let log_level = overrides
        .and_then(|m| get_str(m, "log-level"))
        .or_else(|| get_str(clash_cfg, "log-level"))
        .and_then(normalize_log_level);
    let unified_delay = overrides
        .and_then(|m| get_manageable_bool(m, "unified-delay"))
        .or_else(|| get_manageable_bool(clash_cfg, "unified-delay"));
    let tcp_concurrent = overrides
        .and_then(|m| get_manageable_bool(m, "tcp-concurrent"))
        .or_else(|| get_manageable_bool(clash_cfg, "tcp-concurrent"));
    let auto_close = extract_nyanpasu_v2_auto_close(clash_cfg, app_cfg);
    let (test_url, timeout) = normalize_delay_test(
        get_str(app_cfg, "default_latency_test"),
        get_u64(app_cfg, "default_latency_timeout_ms")
            .or_else(|| get_u64(app_cfg, "default_latency_timeout")),
    );
    let sniffer_mode = overrides
        .and_then(extract_sniffer_mode)
        .or_else(|| extract_sniffer_mode(clash_cfg));
    let find_process_mode = overrides
        .and_then(|m| get_str(m, "find-process-mode"))
        .or_else(|| get_str(clash_cfg, "find-process-mode"))
        .and_then(normalize_find_process_mode_opt);

    if log_level.is_some()
        || unified_delay.is_some()
        || tcp_concurrent.is_some()
        || auto_close.is_some()
        || test_url.is_some()
        || timeout.is_some()
        || sniffer_mode.is_some()
        || find_process_mode.is_some()
    {
        prefs.kernel = Some(ClientKernelPlan {
            log_level: log_level.map_or_else(|| current.log_level.clone(), str::to_owned),
            unified_delay: unified_delay.unwrap_or(current.unified_delay),
            auto_close_connections: auto_close.unwrap_or(current.auto_close_connections),
            default_delay_test_url: test_url
                .map_or_else(|| current.default_delay_test_url.clone(), str::to_owned),
            default_delay_test_timeout_ms: timeout.unwrap_or(current.default_delay_test_timeout_ms),
            tcp_concurrent,
            sniffer_mode,
            find_process_mode: find_process_mode.map(str::to_owned),
        });
    }
    prefs
}

fn ignored_nyanpasu_keys(app_cfg: &Mapping) -> Vec<String> {
    const IGNORED: [&str; 15] = [
        "webdav_url",
        "proxy_auto_config",
        "pac_file_content",
        "tray_event",
        "startup_script",
        "enable_external_controller",
        "clash_core",
        "core",
        "web_ui_list",
        "enable_builtin_enhanced",
        "enable_clash_fields",
        "enable_service_mode",
        "enable_random_port",
        "clash_strategy",
        "clash_tray_selector",
    ];
    let pac_enabled = get_bool(app_cfg, "proxy_auto_config") == Some(true);
    IGNORED
        .into_iter()
        .filter(|&key| match (key, get(app_cfg, key)) {
            ("enable_builtin_enhanced" | "enable_clash_fields", Some(Value::Bool(on))) => !on,
            ("pac_file_content", Some(Value::String(text))) => {
                pac_enabled && !text.trim().is_empty()
            }
            ("pac_file_content", _) => false,
            ("clash_core" | "core", Some(Value::String(text))) => {
                let trimmed = text.trim();
                !trimmed.is_empty()
                    && !matches!(
                        trimmed.to_ascii_lowercase().as_str(),
                        "mihomo" | "mihomo-alpha" | "clash-meta"
                    )
            }
            (_, Some(Value::Bool(on))) => *on,
            (_, Some(Value::String(text))) => !text.trim().is_empty(),
            (_, Some(Value::Sequence(list))) => !list.is_empty(),
            (_, Some(Value::Mapping(map))) => !map.is_empty(),
            (_, Some(_)) => true,
            (_, None) => false,
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// -------------------------------------------------------------------------------------------
// Shared Verge-family helpers

fn dedup_chain_uids(uids: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    uids.into_iter()
        .filter(|uid| seen.insert(uid.clone()))
        .collect()
}

/// Combines one or more YAML Merge documents in chain order into a single Verve Merge YAML.
///
/// Emits [`ClientImportNote::OverridesCombined`] when more than one meaningful merge document is
/// merged into `target`.
fn combine_merge_chain(
    target: &str,
    merges: &[(String, String)],
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let meaningful: Vec<(&str, &str)> = merges
        .iter()
        .filter_map(|(label, text)| meaningful_merge(text).map(|_| (label.as_str(), text.as_str())))
        .collect();
    if meaningful.is_empty() {
        return None;
    }
    if meaningful.len() == 1 {
        return Some(meaningful[0].1.to_owned());
    }

    let mut parsed: Vec<(&str, Mapping)> = Vec::new();
    for (label, text) in meaningful {
        match parse_mapping(text) {
            Ok(map) if !map.is_empty() => parsed.push((text, map)),
            Ok(_) => {}
            Err(error) => {
                notes.push(ClientImportNote::Unparsable {
                    file: format!("profiles/{label}"),
                    error,
                });
            }
        }
    }
    if parsed.is_empty() {
        return None;
    }
    if parsed.len() == 1 {
        return Some(parsed[0].0.to_owned());
    }

    let count = parsed.len();
    let mut iter = parsed.into_iter().map(|(_, map)| map);
    let mut combined = iter.next()?;
    for overlay in iter {
        combine_merge_mappings(&mut combined, overlay);
    }
    notes.push(ClientImportNote::OverridesCombined {
        target: target.to_owned(),
        count,
    });
    Some(to_yaml(&combined))
}

/// Merges `overlay` onto `base` preserving sequential Clash Verge / Nyanpasu merge semantics:
/// - `prepend-*` lists from later merges are inserted ahead of earlier `prepend-*` lists;
/// - `append-*` and `delete-*` lists are extended in order;
/// - all other keys are recursively deep-merged (mappings) or overwritten (scalars/sequences).
fn combine_merge_mappings(base: &mut Mapping, overlay: Mapping) {
    for (key, value) in overlay {
        let key_str = key.as_str();
        if key_str.is_some_and(|k| PREPEND_MERGE_KEYS.contains(&k))
            && let (Some(Value::Sequence(existing)), Value::Sequence(items)) =
                (base.get_mut(&key), &value)
        {
            existing.splice(0..0, items.iter().cloned());
            continue;
        }
        if key_str.is_some_and(|k| EXTEND_MERGE_KEYS.contains(&k))
            && let (Some(Value::Sequence(existing)), Value::Sequence(items)) =
                (base.get_mut(&key), &value)
        {
            existing.extend(items.iter().cloned());
            continue;
        }
        match (base.get_mut(&key), value) {
            (Some(Value::Mapping(base_map)), Value::Mapping(overlay_map)) => {
                deep_merge_mappings(base_map, overlay_map);
            }
            (_, other) => {
                base.insert(key, other);
            }
        }
    }
}

/// Selects the first meaningful JS script in a chain, emitting [`ClientImportNote::PartialMapping`]
/// when additional scripts in the chain had to be skipped.
fn combine_script_chain(
    target: &str,
    scripts: &[(String, String)],
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let (first_name, first_code) = scripts.first()?;
    if scripts.len() > 1 {
        let skipped: Vec<&str> = scripts[1..].iter().map(|(name, _)| name.as_str()).collect();
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "{target}: imported first JavaScript override `{first_name}` and skipped {} additional script(s) ({}) because Verve supports one script per target",
                skipped.len(),
                skipped.join(", ")
            ),
        });
    }
    Some(first_code.clone())
}

fn parse_usage(extra: &Mapping) -> (u64, u64, Option<u64>, Option<i64>) {
    let total = get_u64(extra, "total").filter(|t| *t > 0);
    let expire = get_u64(extra, "expire")
        .filter(|e| *e > 0)
        .and_then(|e| i64::try_from(e).ok());
    (
        get_u64(extra, "upload").unwrap_or(0),
        get_u64(extra, "download").unwrap_or(0),
        total,
        expire,
    )
}

/// Extracts DNS (and optional `hosts`) directly from a Clash/Mihomo config mapping.
fn plan_inline_dns(
    config: &Mapping,
    dns_control: Option<bool>,
    hosts_control: Option<bool>,
    current: &SyncableConfig,
) -> Option<DnsConfig> {
    let dns_map = get(config, "dns")
        .and_then(Value::as_mapping)
        .filter(|map| !map.is_empty())?;
    let explicit_enable = get_bool(dns_map, "enable");
    if dns_control != Some(true) && explicit_enable == Some(false) && dns_map.len() == 1 {
        return None;
    }
    let hosts_map = if hosts_control == Some(false) {
        None
    } else {
        get(config, "hosts")
            .and_then(Value::as_mapping)
            .filter(|h| !h.is_empty())
    };
    let enabled = dns_control.unwrap_or_else(|| explicit_enable.unwrap_or(false));
    Some(extract_dns_yaml(dns_map, hosts_map, enabled, &current.dns))
}

fn extract_bypass(map: &Mapping) -> Option<Vec<String>> {
    let val = get(map, "system_proxy_bypass")?;
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| parse_bypass_list(trimmed));
    }
    string_list(val)
}

fn apply_tun_stack(
    raw_stack: &str,
    tun: &mut verve_config::TunConfig,
    current_stack: &str,
    notes: &mut Vec<ClientImportNote>,
) {
    let stack = raw_stack.to_ascii_lowercase();
    if matches!(stack.as_str(), "system" | "gvisor" | "mixed") {
        tun.stack = stack;
    } else {
        tun.stack = current_stack.to_owned();
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "TUN stack `{raw_stack}` is not supported by Verve; kept `{current_stack}`"
            ),
        });
    }
}

/// Extracts a boolean from either a direct scalar or Nyanpasu v2's `ManageableField<bool>` mapping.
fn get_manageable_bool(map: &Mapping, key: &str) -> Option<bool> {
    let val = get(map, key)?;
    if let Some(flag) = val.as_bool() {
        return Some(flag);
    }
    let inner = val.as_mapping()?;
    for tag_key in ["type", "mode", "control", "kind"] {
        if let Some(tag) = get_str(inner, tag_key)
            && matches!(
                tag.to_ascii_lowercase().as_str(),
                "profile" | "inherit" | "passthrough" | "default" | "unmanaged"
            )
        {
            return None;
        }
    }
    if get_bool(inner, "managed") == Some(false) || get_bool(inner, "enabled") == Some(false) {
        return None;
    }
    for value_key in ["value", "override", "custom", "nyanpasu", "set"] {
        if let Some(flag) = get_bool(inner, value_key) {
            return Some(flag);
        }
    }
    None
}

fn extract_nyanpasu_mixed_port(
    app_cfg: &Mapping,
    clash_cfg: &Mapping,
    overrides: Option<&Mapping>,
    current_port: u16,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> u16 {
    // v2 `clash-config.yaml` structured `mixed_port: { kind, start_port }` (or scalar).
    if let Some(val) = get(clash_cfg, "mixed_port") {
        if let Some(map) = val.as_mapping() {
            if let Some(kind) = get_str(map, "kind").or_else(|| get_str(map, "type"))
                && kind.eq_ignore_ascii_case("random")
            {
                notes.push(ClientImportNote::PartialMapping {
                    detail: format!(
                        "Nyanpasu random mixed port mode is not supported by Verve; kept port {current_port}"
                    ),
                });
                return current_port;
            }
            let candidate = get_u64(map, "start_port")
                .or_else(|| get_u64(map, "port"))
                .and_then(|port| u16::try_from(port).ok());
            return extract_mixed_port_checked(candidate, current_port, port_free, notes);
        }
        if let Some(port) = val.as_u64().and_then(|port| u16::try_from(port).ok()) {
            return extract_mixed_port_checked(Some(port), current_port, port_free, notes);
        }
    }

    // v1 `nyanpasu-config.yaml` (`verge_mixed_port`) or flat clash config (`mixed-port`).
    let candidate = get_u64(app_cfg, "verge_mixed_port")
        .or_else(|| overrides.and_then(|m| get_u64(m, "mixed-port")))
        .or_else(|| get_u64(clash_cfg, "mixed-port"))
        .and_then(|port| u16::try_from(port).ok());
    extract_mixed_port_checked(candidate, current_port, port_free, notes)
}

fn extract_nyanpasu_v2_auto_close(clash_cfg: &Mapping, app_cfg: &Mapping) -> Option<bool> {
    if let Some(bc) = get(clash_cfg, "break_connection").and_then(Value::as_mapping)
        && let Some(val) = get(bc, "on_proxy_change")
    {
        if let Some(flag) = val.as_bool() {
            return Some(flag);
        }
        if let Some(mode) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(!matches!(
                mode.to_ascii_lowercase().as_str(),
                "off" | "none" | "false"
            ));
        }
    }
    get_bool(app_cfg, "auto_close_connection")
}

/// Parses `hotkeys` for Original Clash Verge and Clash Nyanpasu.
///
/// When `allow_enable_toggle` is `false`, `enable_global_hotkey` is ignored (Original Clash Verge
/// has no such switch and enables hotkeys whenever mapped entries exist).
fn plan_verge_family_hotkeys(
    cfg: &Mapping,
    allow_enable_toggle: bool,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<HotkeysConfig> {
    let explicit_enabled = allow_enable_toggle
        .then(|| get_bool(cfg, "enable_global_hotkey"))
        .flatten();
    let list = get(cfg, "hotkeys").and_then(Value::as_sequence);
    if explicit_enabled.is_none() && list.is_none_or(Vec::is_empty) {
        return None;
    }
    let mut used: HashSet<String> = HashSet::new();
    let mut bindings = Vec::new();
    for entry in list.into_iter().flatten().filter_map(Value::as_str) {
        let mapped = entry.split_once(',').and_then(|(func, key)| {
            let target = VERGE_FAMILY_HOTKEY_ACTIONS
                .iter()
                .find(|(name, _)| *name == func.trim())?
                .1;
            Some((target, extract_hotkey_shortcut(key)?))
        });
        let Some((target, key)) = mapped.filter(|(_, key)| !used.contains(key)) else {
            notes.push(ClientImportNote::UnmappedHotkey(entry.to_owned()));
            continue;
        };
        used.insert(key.clone());
        bindings.push((target, key));
    }
    let enabled = explicit_enabled.or_else(|| (!bindings.is_empty()).then_some(true));
    if enabled.is_none() && bindings.is_empty() {
        return None;
    }
    apply_hotkey_bindings(enabled, bindings, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_switch_follows_per_profile_settings_since_cvr_2_5() {
        let map = |text: &str| parse_mapping(text).unwrap();
        assert!(!dns_override_enabled(&map("{}")));
        assert!(dns_override_enabled(&map("enable_dns_settings: true\n")));
        assert!(!dns_override_enabled(&map(
            "enable_dns_settings: true\nprofile_dns_settings:\n  a: { enabled: false }\n"
        )));
        assert!(dns_override_enabled(&map(
            "profile_dns_settings:\n  a: { enabled: true }\n"
        )));
    }

    #[test]
    fn ignored_verge_keys_skips_cvr_defaults_and_inactive_pac() {
        let map = |text: &str| parse_mapping(text).unwrap();

        // CVR's default `enable_builtin_enhanced: true` and inactive `pac_file_content` stay silent.
        let defaults = map("enable_builtin_enhanced: true\n\
             proxy_auto_config: false\n\
             pac_file_content: \"function FindProxyForURL(u, h) { return 'DIRECT'; }\"\n\
             clash_core: verge-mihomo\n");
        assert!(ignored_verge_keys(&defaults).is_empty());

        // Inactive `pac_file_content` is also skipped when `proxy_auto_config` is omitted.
        let omitted_pac_switch = map("pac_file_content: \"function FindProxyForURL() {}\"\n");
        assert!(ignored_verge_keys(&omitted_pac_switch).is_empty());

        // Explicit `enable_builtin_enhanced: false` and active PAC script are reported.
        let active_non_defaults = map("enable_builtin_enhanced: false\n\
             proxy_auto_config: true\n\
             pac_file_content: \"function FindProxyForURL(u, h) { return 'DIRECT'; }\"\n");
        assert_eq!(
            ignored_verge_keys(&active_non_defaults),
            [
                "enable_builtin_enhanced",
                "pac_file_content",
                "proxy_auto_config"
            ]
        );

        // Active PAC mode with blank content only flags `proxy_auto_config`.
        let blank_pac = map("proxy_auto_config: true\npac_file_content: \"   \"\n");
        assert_eq!(ignored_verge_keys(&blank_pac), ["proxy_auto_config"]);
    }

    #[test]
    fn combine_merge_chain_preserves_order_and_emits_note_when_multiple() {
        let mut notes = Vec::new();
        let single = combine_merge_chain(
            "Global",
            &[("m1.yaml".into(), "mode: rule\n".into())],
            &mut notes,
        );
        assert_eq!(single.as_deref(), Some("mode: rule\n"));
        assert!(notes.is_empty());

        let combined = combine_merge_chain(
            "Global",
            &[
                (
                    "m1.yaml".into(),
                    "prepend-rules:\n  - DOMAIN,a.example,DIRECT\nappend-rules:\n  - DOMAIN,z1.example,PROXY\ndns:\n  enable: true\n  nameserver:\n    - 1.1.1.1\n".into(),
                ),
                ("empty.yaml".into(), "# comment only\n".into()),
                (
                    "m2.yaml".into(),
                    "prepend-rules:\n  - DOMAIN,b.example,DIRECT\nappend-rules:\n  - DOMAIN,z2.example,PROXY\ndns:\n  nameserver:\n    - 8.8.8.8\n".into(),
                ),
            ],
            &mut notes,
        )
        .expect("combined merge");
        assert_eq!(
            notes,
            [ClientImportNote::OverridesCombined {
                target: "Global".into(),
                count: 2,
            }]
        );
        let parsed = parse_mapping(&combined).unwrap();
        assert_eq!(
            string_list(parsed.get("prepend-rules").unwrap()).unwrap(),
            ["DOMAIN,b.example,DIRECT", "DOMAIN,a.example,DIRECT"]
        );
        assert_eq!(
            string_list(parsed.get("append-rules").unwrap()).unwrap(),
            ["DOMAIN,z1.example,PROXY", "DOMAIN,z2.example,PROXY"]
        );
        let dns = parsed.get("dns").unwrap().as_mapping().unwrap();
        assert_eq!(get_bool(dns, "enable"), Some(true));
        assert_eq!(
            string_list(dns.get("nameserver").unwrap()).unwrap(),
            ["8.8.8.8"]
        );
    }

    #[test]
    fn combine_script_chain_imports_first_and_warns_about_extras() {
        let mut notes = Vec::new();
        let out = combine_script_chain(
            "Global",
            &[
                (
                    "Script A".into(),
                    "function main(c) { c.mode = 'rule'; return c; }".into(),
                ),
                (
                    "Script B".into(),
                    "function main(c) { c.ipv6 = true; return c; }".into(),
                ),
            ],
            &mut notes,
        )
        .expect("first script kept");
        assert!(out.contains("rule"));
        assert!(matches!(
            notes.as_slice(),
            [ClientImportNote::PartialMapping { detail }]
                if detail.contains("Script A") && detail.contains("Script B")
        ));
    }

    #[test]
    fn nyanpasu_v1_kind_parses_tagged_scripts_and_legacy_strings() {
        let map = |text: &str| parse_mapping(text).unwrap();
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type: remote\n")),
            NyanpasuV1Kind::Remote
        );
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type: merge\n")),
            NyanpasuV1Kind::Merge
        );
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type:\n  script: javascript\n")),
            NyanpasuV1Kind::ScriptJs
        );
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type:\n  script: lua\n")),
            NyanpasuV1Kind::ScriptLua
        );
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type: script\n")),
            NyanpasuV1Kind::ScriptJs
        );
        assert_eq!(
            parse_nyanpasu_v1_kind(&map("type:\n  script: python\n")),
            NyanpasuV1Kind::ScriptUnsupported("python".into())
        );
    }

    #[test]
    fn manageable_bool_and_nyanpasu_v2_fields_handle_scalar_and_tagged_forms() {
        let map = |text: &str| parse_mapping(text).unwrap();
        assert_eq!(
            get_manageable_bool(&map("ipv6: true\n"), "ipv6"),
            Some(true)
        );
        assert_eq!(
            get_manageable_bool(&map("ipv6:\n  type: nyanpasu\n  value: true\n"), "ipv6"),
            Some(true)
        );
        assert_eq!(
            get_manageable_bool(&map("ipv6:\n  type: profile\n  value: true\n"), "ipv6"),
            None
        );
        assert_eq!(
            get_manageable_bool(&map("ipv6:\n  managed: false\n  value: true\n"), "ipv6"),
            None
        );
        assert_eq!(
            get_manageable_bool(&map("ipv6:\n  override: false\n"), "ipv6"),
            Some(false)
        );

        let mut notes = Vec::new();
        let random_port = extract_nyanpasu_mixed_port(
            &Mapping::new(),
            &map("mixed_port:\n  kind: random\n  start_port: 17890\n"),
            None,
            7897,
            &|_| true,
            &mut notes,
        );
        assert_eq!(random_port, 7897);
        assert!(matches!(
            notes.as_slice(),
            [ClientImportNote::PartialMapping { detail }] if detail.contains("random")
        ));

        let fixed_port = extract_nyanpasu_mixed_port(
            &Mapping::new(),
            &map("mixed_port:\n  kind: fixed\n  start_port: 17890\n"),
            None,
            7897,
            &|_| true,
            &mut notes,
        );
        assert_eq!(fixed_port, 17890);

        assert_eq!(
            extract_nyanpasu_v2_auto_close(
                &map("break_connection:\n  on_proxy_change: off\n"),
                &Mapping::new(),
            ),
            Some(false)
        );
        assert_eq!(
            extract_nyanpasu_v2_auto_close(
                &map("break_connection:\n  on_proxy_change: proxy_group\n"),
                &Mapping::new(),
            ),
            Some(true)
        );
    }
}
