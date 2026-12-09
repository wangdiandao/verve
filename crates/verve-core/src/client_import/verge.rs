//! Parsers for the Clash Verge family: Clash Verge Rev, Clash Nyanpasu, and original Clash Verge.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_yaml_ng::{Mapping, Value};
use verve_config::{
    DnsConfig, HotkeysConfig, MAX_DELAY_TEST_TIMEOUT_MS, MAX_SYSPROXY_GUARD_INTERVAL_SECS,
    MIN_DELAY_TEST_TIMEOUT_MS, MIN_SYSPROXY_GUARD_INTERVAL_SECS, ProfileSource, SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    HotkeyTarget, ReadContext, apply_hotkey_bindings, build_profile_merge, extract_dns_yaml,
    extract_hotkey_shortcut, extract_mixed_port_checked, extract_tun_config, get, get_bool,
    get_str, get_u64, is_http_url, meaningful_merge, meaningful_script, normalize_locale_tag,
    normalize_log_level, parse_bypass_list, parse_hex_rgb, parse_mapping,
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
        ImportClient::ClashNyanpasu | ImportClient::ClashVerge => Err(CoreError::InvalidInput(
            format!("{} import is not implemented yet", client.display_name()),
        )),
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

    // Global Merge / Script: always applied by CVR.
    if let Some(item) = by_uid.get(CVR_GLOBAL_MERGE_UID)
        && let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
    {
        plan.global_merge = meaningful_merge(&text);
    }
    if let Some(item) = by_uid.get(CVR_GLOBAL_SCRIPT_UID)
        && let Some(text) = ctx.read_file_in_dir("profiles", &item.file)
    {
        plan.global_script = meaningful_script(&text);
    }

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
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins: get_u64(&item.option, "update_interval")
                    .and_then(|mins| u32::try_from(mins).ok())
                    .filter(|mins| *mins > 0),
                use_proxy: get_bool(&item.option, "self_proxy").unwrap_or(false),
                user_agent: get_str(&item.option, "user_agent").map(str::to_owned),
                timeout_secs: get_u64(&item.option, "timeout_seconds")
                    .filter(|secs| *secs > 0)
                    .map(|secs| secs.clamp(1, 300)),
            },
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
    let auto_close = get_bool(verge, "auto_close_connection");
    let test_url = get_str(verge, "default_latency_test").filter(|url| is_http_url(url));
    let timeout = get_u64(verge, "default_latency_timeout").filter(|ms| *ms > 0);
    if log_level.is_some()
        || unified_delay.is_some()
        || auto_close.is_some()
        || test_url.is_some()
        || timeout.is_some()
    {
        prefs.kernel = Some(ClientKernelPlan {
            log_level: log_level.map_or_else(|| current.log_level.clone(), str::to_owned),
            unified_delay: unified_delay.unwrap_or(current.unified_delay),
            auto_close_connections: auto_close.unwrap_or(current.auto_close_connections),
            default_delay_test_url: test_url
                .map_or_else(|| current.default_delay_test_url.clone(), str::to_owned),
            default_delay_test_timeout_ms: timeout
                .map_or(current.default_delay_test_timeout_ms, |ms| {
                    ms.clamp(MIN_DELAY_TEST_TIMEOUT_MS, MAX_DELAY_TEST_TIMEOUT_MS)
                }),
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
}
