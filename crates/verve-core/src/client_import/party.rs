//! Parsers for Clash Party / Mihomo Party and Sparkle.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_yaml_ng::{Mapping, Value};
use verve_config::{
    DnsConfig, HotkeysConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS, ProfileSource,
    SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    HotkeyTarget, ReadContext, apply_hotkey_bindings, deep_merge_mappings, extract_dns_yaml,
    extract_hotkey_shortcut, extract_mixed_port_checked, extract_sniffer_mode, extract_tun_config,
    get, get_bool, get_str, get_string_or_number, get_u64, is_age_encrypted, is_http_url,
    meaningful_merge, meaningful_script, normalize_find_process_mode_opt, normalize_locale_tag,
    normalize_log_level, normalize_theme_mode, parse_bypass_list, parse_mapping, string_list,
    to_yaml,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

/// Mapped Clash Party / Sparkle hotkey keys in `config.yaml`.
const PARTY_HOTKEY_KEYS: [(&str, HotkeyTarget); 3] = [
    ("showWindowShortcut", HotkeyTarget::Window),
    ("triggerSysProxyShortcut", HotkeyTarget::SystemProxy),
    ("triggerTunShortcut", HotkeyTarget::Tun),
];

/// Known Clash Party / Sparkle hotkey keys without a Verve action.
const PARTY_UNMAPPED_HOTKEY_KEYS: [&str; 7] = [
    "showFloatingWindowShortcut",
    "ruleModeShortcut",
    "globalModeShortcut",
    "directModeShortcut",
    "restartAppShortcut",
    "quitWithoutCoreShortcut",
    "copyEnvShortcut",
];

/// Sequence directive keys whose prepends stack at the front when combining overrides.
const PREPEND_DIRECTIVE_KEYS: [&str; 3] =
    ["prepend-rules", "prepend-proxies", "prepend-proxy-groups"];

/// Sequence directive keys whose entries append in application order when combining overrides.
const EXTEND_DIRECTIVE_KEYS: [&str; 6] = [
    "append-rules",
    "append-proxies",
    "append-proxy-groups",
    "delete-rules",
    "delete-proxies",
    "delete-proxy-groups",
];

/// Sparkle-injected JS override globals that are unavailable in Verve's QuickJS sandbox.
const SPARKLE_JS_HELPERS: [(&str, &str); 5] = [
    ("fetch", "fetch("),
    ("yaml", "yaml."),
    ("b64d", "b64d("),
    ("b64e", "b64e("),
    ("Buffer", "Buffer."),
];

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    if !matches!(client, ImportClient::ClashParty | ImportClient::Sparkle) {
        return Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to party parser",
            client.id()
        )));
    }

    let config = ctx.read_yaml_mapping("config.yaml").unwrap_or_default();
    let mihomo = ctx.read_yaml_mapping("mihomo.yaml").unwrap_or_default();
    let profile_index = ctx.read_yaml_mapping("profile.yaml");
    let override_index = ctx.read_yaml_mapping("override.yaml");

    let mut plan = ClientImportPlan::new(client, ctx.source_path.clone());

    let overrides = override_index
        .as_ref()
        .map(|index| load_overrides(client, ctx, index))
        .unwrap_or_default();

    plan_global_overrides(&overrides, &mut plan, &mut ctx.notes);

    if let Some(index) = profile_index {
        plan_profiles(client, ctx, &index, &overrides, &mut plan);
    }

    plan.dns = plan_dns(client, &mihomo, &config, ctx.current);

    if !mihomo.is_empty() || !config.is_empty() {
        plan.network = Some(plan_network(
            &mihomo,
            &config,
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let preferences = plan_preferences(&mihomo, &config, ctx.current, &mut ctx.notes);
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_config_keys(&config, &mihomo);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }

    Ok(plan)
}

// -------------------------------------------------------------------------------------------
// override.yaml loading, YAML translation, and multi-override combining

#[derive(Debug, Clone)]
enum OverrideBody {
    Yaml(Mapping),
    Js(String),
}

#[derive(Debug, Clone)]
struct LoadedOverride {
    name: String,
    global: bool,
    body: OverrideBody,
}

#[derive(Default)]
struct OverrideCatalog {
    items: Vec<LoadedOverride>,
    by_id: BTreeMap<String, usize>,
    global_ids: HashSet<String>,
}

fn load_overrides(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
) -> OverrideCatalog {
    let mut catalog = OverrideCatalog::default();
    let Some(items) = get(index, "items").and_then(Value::as_sequence) else {
        return catalog;
    };

    let mut seen_ids = HashSet::new();
    for item in items.iter().filter_map(Value::as_mapping) {
        let Some(id) = get_string_or_number(item, "id") else {
            continue;
        };
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let disabled = get_bool(item, "disabled") == Some(true)
            || get_bool(item, "enabled") == Some(false)
            || get_bool(item, "enable") == Some(false);
        if disabled {
            continue;
        }
        let name = get_str(item, "name").unwrap_or(&id).to_owned();
        let ext = get_str(item, "ext")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let global = get_bool(item, "global").unwrap_or(false);
        if !matches!(ext.as_str(), "yaml" | "yml" | "js") {
            continue;
        }

        let file_name = format!("{id}.{ext}");
        let Some(text) = ctx.read_file_in_dir("override", &file_name) else {
            continue;
        };
        if is_age_encrypted(&text) {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("Override `{name}` is AGE-encrypted and was skipped"),
            });
            continue;
        }

        let body = if ext == "js" {
            let Some(script) = meaningful_script(&text) else {
                continue;
            };
            warn_party_js_helpers(client, &name, &script, &mut ctx.notes);
            OverrideBody::Js(script)
        } else {
            let parsed = match parse_mapping(&text) {
                Ok(map) => map,
                Err(error) => {
                    ctx.notes.push(ClientImportNote::Unparsable {
                        file: format!("override/{file_name}"),
                        error,
                    });
                    continue;
                }
            };
            if parsed.is_empty() {
                continue;
            }
            let translated = translate_party_yaml_override(&name, parsed, &mut ctx.notes);
            if translated.is_empty() {
                continue;
            }
            OverrideBody::Yaml(translated)
        };

        let idx = catalog.items.len();
        if global {
            catalog.global_ids.insert(id.clone());
        }
        catalog.by_id.insert(id, idx);
        catalog.items.push(LoadedOverride { name, global, body });
    }

    catalog
}

fn plan_global_overrides(
    catalog: &OverrideCatalog,
    plan: &mut ClientImportPlan,
    notes: &mut Vec<ClientImportNote>,
) {
    let mut yaml_maps = Vec::new();
    let mut js_scripts = Vec::new();

    for item in catalog.items.iter().filter(|ov| ov.global) {
        match &item.body {
            OverrideBody::Yaml(map) => yaml_maps.push(map.clone()),
            OverrideBody::Js(code) => js_scripts.push((item.name.as_str(), code.as_str())),
        }
    }

    plan.global_merge = combine_yaml_overrides("Global", yaml_maps, notes);
    plan.global_script = combine_js_overrides("Global", &js_scripts, notes);
}

/// Translates Mihomo Party / Sparkle `deepMerge` YAML override syntax into Verve Merge YAML.
///
/// - Top-level `+rules`/`rules+`, `+proxies`/`proxies+`, `+proxy-groups`/`proxy-groups+` become
///   Verve's `prepend-*` and `append-*` sequence directives.
/// - `!key` and `key!` full-object replacement markers are stripped and reported via
///   [`ClientImportNote::PartialMapping`].
/// - Other `+key`/`key+` array markers and `<key>` angle-bracket escaping are stripped and
///   reported via [`ClientImportNote::PartialMapping`].
fn translate_party_yaml_override(
    override_name: &str,
    map: Mapping,
    notes: &mut Vec<ClientImportNote>,
) -> Mapping {
    let mut out = Mapping::new();
    let mut replaced_keys = BTreeSet::new();
    let mut unsupported_plus_keys = BTreeSet::new();
    let mut escaped_keys = BTreeSet::new();

    translate_mapping_recursive(
        map,
        true,
        &mut out,
        &mut replaced_keys,
        &mut unsupported_plus_keys,
        &mut escaped_keys,
    );

    if !replaced_keys.is_empty() {
        let keys: Vec<String> = replaced_keys.into_iter().collect();
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Override `{override_name}` uses `!` replacement semantics on [{}]; \
                 converted to standard deep-merge keys in Verve",
                keys.join(", ")
            ),
        });
    }
    if !unsupported_plus_keys.is_empty() {
        let keys: Vec<String> = unsupported_plus_keys.into_iter().collect();
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Override `{override_name}` uses `+` array merge on [{}]; \
                 Verve only supports prepend/append on rules, proxies, and proxy-groups, \
                 so these keys were flattened to regular keys",
                keys.join(", ")
            ),
        });
    }
    if !escaped_keys.is_empty() {
        let keys: Vec<String> = escaped_keys.into_iter().collect();
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Override `{override_name}` uses angle-bracket key escaping on [{}]; \
                 brackets were stripped",
                keys.join(", ")
            ),
        });
    }

    out
}

fn translate_mapping_recursive(
    map: Mapping,
    is_root: bool,
    out: &mut Mapping,
    replaced_keys: &mut BTreeSet<String>,
    unsupported_plus_keys: &mut BTreeSet<String>,
    escaped_keys: &mut BTreeSet<String>,
) {
    for (raw_key, raw_val) in map {
        let value = match raw_val {
            Value::Mapping(nested) => {
                let mut child = Mapping::new();
                translate_mapping_recursive(
                    nested,
                    false,
                    &mut child,
                    replaced_keys,
                    unsupported_plus_keys,
                    escaped_keys,
                );
                Value::Mapping(child)
            }
            other => other,
        };

        let Some(key_str) = raw_key.as_str() else {
            out.insert(raw_key, value);
            continue;
        };

        // `<key>` literal key escaping
        if key_str.len() > 2 && key_str.starts_with('<') && key_str.ends_with('>') {
            let clean = &key_str[1..key_str.len() - 1];
            escaped_keys.insert(clean.to_owned());
            insert_or_merge(out, Value::from(clean), value);
            continue;
        }

        // `!key` or `key!` replacement semantics
        if let Some(clean) = key_str
            .strip_prefix('!')
            .or_else(|| key_str.strip_suffix('!'))
            .filter(|k| !k.is_empty())
        {
            replaced_keys.insert(clean.to_owned());
            insert_or_merge(out, Value::from(clean), value);
            continue;
        }

        // Leading `+key` -> prepend
        if let Some(clean) = key_str.strip_prefix('+').filter(|k| !k.is_empty()) {
            if is_root
                && let Some(directive) = match clean {
                    "rules" => Some("prepend-rules"),
                    "proxies" => Some("prepend-proxies"),
                    "proxy-groups" => Some("prepend-proxy-groups"),
                    _ => None,
                }
            {
                merge_sequence_directive(out, directive, value, true);
            } else {
                unsupported_plus_keys.insert(key_str.to_owned());
                insert_or_merge(out, Value::from(clean), value);
            }
            continue;
        }

        // Trailing `key+` -> append
        if let Some(clean) = key_str.strip_suffix('+').filter(|k| !k.is_empty()) {
            if is_root
                && let Some(directive) = match clean {
                    "rules" => Some("append-rules"),
                    "proxies" => Some("append-proxies"),
                    "proxy-groups" => Some("append-proxy-groups"),
                    _ => None,
                }
            {
                merge_sequence_directive(out, directive, value, false);
            } else {
                unsupported_plus_keys.insert(key_str.to_owned());
                insert_or_merge(out, Value::from(clean), value);
            }
            continue;
        }

        if is_root && PREPEND_DIRECTIVE_KEYS.contains(&key_str) {
            merge_sequence_directive(out, key_str, value, true);
        } else if is_root && EXTEND_DIRECTIVE_KEYS.contains(&key_str) {
            merge_sequence_directive(out, key_str, value, false);
        } else {
            insert_or_merge(out, raw_key, value);
        }
    }
}

fn insert_or_merge(target: &mut Mapping, key: Value, value: Value) {
    match (target.get_mut(&key), value) {
        (Some(Value::Mapping(existing)), Value::Mapping(incoming)) => {
            deep_merge_mappings(existing, incoming);
        }
        (_, other) => {
            target.insert(key, other);
        }
    }
}

fn merge_sequence_directive(target: &mut Mapping, key: &str, value: Value, prepend: bool) {
    let Value::Sequence(items) = value else {
        target.insert(Value::from(key), value);
        return;
    };
    if items.is_empty() {
        return;
    }
    let slot = target
        .entry(Value::from(key))
        .or_insert_with(|| Value::Sequence(Vec::new()));
    if !slot.is_sequence() {
        *slot = Value::Sequence(Vec::new());
    }
    if let Value::Sequence(existing) = slot {
        if prepend {
            existing.splice(0..0, items);
        } else {
            existing.extend(items);
        }
    }
}

/// Combines one or more translated YAML override mappings in application order into a single
/// Verve Merge YAML document.
fn combine_yaml_overrides(
    target: &str,
    mappings: Vec<Mapping>,
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let non_empty: Vec<Mapping> = mappings.into_iter().filter(|m| !m.is_empty()).collect();
    if non_empty.is_empty() {
        return None;
    }
    let count = non_empty.len();
    let mut combined = Mapping::new();
    for map in non_empty {
        for (key, value) in map {
            if let Some(key_str) = key.as_str() {
                if PREPEND_DIRECTIVE_KEYS.contains(&key_str) {
                    merge_sequence_directive(&mut combined, key_str, value, true);
                    continue;
                }
                if EXTEND_DIRECTIVE_KEYS.contains(&key_str) {
                    merge_sequence_directive(&mut combined, key_str, value, false);
                    continue;
                }
            }
            insert_or_merge(&mut combined, key, value);
        }
    }
    if count > 1 {
        notes.push(ClientImportNote::OverridesCombined {
            target: target.to_owned(),
            count,
        });
    }
    meaningful_merge(&to_yaml(&combined))
}

/// Chains one or more `function main(config)` JS overrides into a single Verve JS override.
///
/// A single script is returned verbatim; multiple scripts are wrapped in isolated IIFEs executed
/// sequentially inside an `async function main(config, profileName)` wrapper so top-level
/// declarations never collide.
fn combine_js_overrides(
    target: &str,
    scripts: &[(&str, &str)],
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    match scripts {
        [] => None,
        [(_, single)] => Some((*single).to_owned()),
        many => {
            notes.push(ClientImportNote::OverridesCombined {
                target: target.to_owned(),
                count: many.len(),
            });
            let mut out = format!(
                "// Combined from {} JavaScript overrides ({target})\n\
                 async function main(config, profileName) {{\n\
                   const __steps = [\n",
                many.len()
            );
            for (name, body) in many {
                let safe_name = name.replace(['\r', '\n'], " ");
                out.push_str("    (function () {\n");
                out.push_str(&format!("      // Override: {safe_name}\n"));
                for line in body.lines() {
                    out.push_str("      ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push_str("      return typeof main === \"function\" ? main : null;\n");
                out.push_str("    })(),\n");
            }
            out.push_str(
                "  ];\n\
                   for (const __fn of __steps) {\n\
                     if (__fn) {\n\
                       const __next = await __fn(config, profileName);\n\
                       if (__next !== undefined) config = __next;\n\
                     }\n\
                   }\n\
                   return config;\n\
                 }\n",
            );
            Some(out)
        }
    }
}

fn warn_party_js_helpers(
    client: ImportClient,
    name: &str,
    script: &str,
    notes: &mut Vec<ClientImportNote>,
) {
    let used: Vec<&str> = SPARKLE_JS_HELPERS
        .into_iter()
        .filter(|(_, needle)| script.contains(needle))
        .map(|(label, _)| label)
        .collect();
    if !used.is_empty() {
        let client_label = match client {
            ImportClient::Sparkle => "Sparkle",
            _ => "Clash Party",
        };
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "{client_label} JS override `{name}` references helper(s) [{}] that are not available \
                 in Verve's QuickJS sandbox; review before enabling",
                used.join(", ")
            ),
        });
    }
}

// -------------------------------------------------------------------------------------------
// profile.yaml and Clash Party rules/<id>.yaml

struct PartyProfileItem {
    id: String,
    name: String,
    kind: String,
    url: Option<String>,
    interval_mins: Option<u32>,
    cron_interval: Option<String>,
    auto_update: Option<bool>,
    updated_secs: Option<i64>,
    home: Option<String>,
    override_ids: Vec<String>,
    extra: Option<Mapping>,
    user_agent: Option<String>,
    use_proxy: bool,
    timeout_secs: Option<u64>,
    substore: bool,
    plugin_id: Option<String>,
    has_age_config: bool,
    has_auth_token: bool,
}

fn parse_profile_items(index: &Mapping) -> Vec<PartyProfileItem> {
    let mut seen = HashSet::new();
    let Some(items) = get(index, "items").and_then(Value::as_sequence) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(Value::as_mapping)
        .filter_map(|item| {
            let id = get_string_or_number(item, "id")?;
            if !seen.insert(id.clone()) {
                return None;
            }
            let name = get_str(item, "name").unwrap_or(&id).to_owned();
            let kind = get_str(item, "type")
                .unwrap_or("local")
                .to_ascii_lowercase();
            let url = get_str(item, "url").map(str::to_owned);

            let (interval_mins, cron_interval) = match get(item, "interval") {
                Some(Value::Number(n)) => (
                    n.as_u64()
                        .and_then(|m| u32::try_from(m).ok())
                        .filter(|m| *m > 0),
                    None,
                ),
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if let Ok(mins) = trimmed.parse::<u32>() {
                        ((mins > 0).then_some(mins), None)
                    } else if !trimmed.is_empty() {
                        (None, Some(trimmed.to_owned()))
                    } else {
                        (None, None)
                    }
                }
                _ => (None, None),
            };

            let updated_secs = get_u64(item, "updated")
                .filter(|t| *t > 0)
                .map(|raw| {
                    if raw >= 1_000_000_000_000 {
                        raw / 1000
                    } else {
                        raw
                    }
                })
                .and_then(|secs| i64::try_from(secs).ok());

            let home = get_str(item, "customHome")
                .or_else(|| get_str(item, "home"))
                .map(str::to_owned);

            let override_ids = get(item, "override")
                .and_then(Value::as_sequence)
                .map(|seq| {
                    seq.iter()
                        .filter_map(|v| {
                            v.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let user_agent = get_str(item, "userAgent")
                .or_else(|| get_str(item, "ua"))
                .map(str::to_owned);

            let has_age_config = get_str(item, "ageSecretKey").is_some()
                || get_str(item, "ageIdentity").is_some()
                || get_str(item, "ageRecipient").is_some();

            Some(PartyProfileItem {
                id,
                name,
                kind,
                url,
                interval_mins,
                cron_interval,
                auto_update: get_bool(item, "autoUpdate"),
                updated_secs,
                home,
                override_ids,
                extra: get(item, "extra").and_then(Value::as_mapping).cloned(),
                user_agent,
                use_proxy: get_bool(item, "useProxy").unwrap_or(false),
                timeout_secs: get_u64(item, "updateTimeout")
                    .filter(|secs| *secs > 0)
                    .map(|secs| secs.clamp(1, 300)),
                substore: get_bool(item, "substore").unwrap_or(false),
                plugin_id: get_str(item, "pluginId").map(str::to_owned),
                has_age_config,
                has_auth_token: get_str(item, "authToken").is_some(),
            })
        })
        .collect()
}

fn plan_profiles(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
    overrides: &OverrideCatalog,
    plan: &mut ClientImportPlan,
) {
    let items = parse_profile_items(index);
    let current_id = get_string_or_number(index, "current");
    let mut existing = ctx.existing_profiles();

    for item in items {
        let is_remote_kind = item.kind == "remote";
        let http_url = is_remote_kind
            .then(|| item.url.clone())
            .flatten()
            .filter(|url| is_http_url(url));

        let non_standard_remote =
            is_remote_kind && (item.substore || item.plugin_id.is_some() || http_url.is_none());

        let yaml = ctx.read_file_in_dir("profiles", &format!("{}.yaml", item.id));

        if yaml.as_deref().is_some_and(is_age_encrypted) {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{}` is AGE-encrypted and cannot be imported",
                    item.name
                ),
            });
            continue;
        }
        if item.has_age_config {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{}` uses AGE encryption settings that are not supported by Verve",
                    item.name
                ),
            });
        }

        let effective_remote_url = if non_standard_remote { None } else { http_url };

        if is_remote_kind && effective_remote_url.is_none() {
            if item.substore || item.plugin_id.is_some() {
                let Some(ref text) = yaml else {
                    ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                        name: item.name.clone(),
                    });
                    continue;
                };
                if existing.has_local_content(text) {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
                ctx.notes.push(ClientImportNote::PartialMapping {
                    detail: format!(
                        "Profile `{}` relies on Sub-Store or a Clash Party plugin; \
                         imported its cached YAML as a local profile",
                        item.name
                    ),
                });
            } else {
                ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                    name: item.name.clone(),
                });
                continue;
            }
        } else if let Some(url) = effective_remote_url.as_deref() {
            if existing.has_remote_url(url) {
                ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                    name: item.name.clone(),
                });
                continue;
            }
            if yaml.is_none() {
                ctx.notes.push(ClientImportNote::RemoteProfileNeedsRefresh {
                    name: item.name.clone(),
                });
            }
        } else {
            match &yaml {
                None => {
                    ctx.notes.push(ClientImportNote::LocalProfileSkipped {
                        name: item.name.clone(),
                    });
                    continue;
                }
                Some(text) if existing.has_local_content(text) => {
                    ctx.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
                Some(_) => {}
            }
        }

        if let Some(ref cron) = item.cron_interval {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{}` uses cron update schedule `{cron}` which Verve does not support; \
                     automatic refresh interval was left unset",
                    item.name
                ),
            });
        }
        if item.has_auth_token {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{}` has an `authToken` header that Verve does not import",
                    item.name
                ),
            });
        }

        // Collect per-profile YAML & JS overrides (skipping IDs already applied globally).
        let mut yaml_maps = Vec::new();
        let mut js_scripts: Vec<(&str, &str)> = Vec::new();
        let mut seen_ov = HashSet::new();
        for ov_id in &item.override_ids {
            if overrides.global_ids.contains(ov_id) || !seen_ov.insert(ov_id.as_str()) {
                continue;
            }
            if let Some(&idx) = overrides.by_id.get(ov_id) {
                let ov = &overrides.items[idx];
                match &ov.body {
                    OverrideBody::Yaml(map) => yaml_maps.push(map.clone()),
                    OverrideBody::Js(code) => js_scripts.push((ov.name.as_str(), code.as_str())),
                }
            }
        }

        // Clash Party per-profile rule patches in `rules/<id>.yaml`.
        if client == ImportClient::ClashParty
            && let Some(rules_text) = ctx.read_file_in_dir("rules", &format!("{}.yaml", item.id))
            && let Some(rule_patch) =
                parse_party_rules_patch(&item.name, &rules_text, &mut ctx.notes)
        {
            yaml_maps.push(rule_patch);
        }

        let merge_yaml = combine_yaml_overrides(&item.name, yaml_maps, &mut ctx.notes);
        let script = combine_js_overrides(&item.name, &js_scripts, &mut ctx.notes);

        let update_interval_mins = if item.auto_update == Some(false) {
            None
        } else {
            item.interval_mins
        };
        let source = match effective_remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins,
                use_proxy: item.use_proxy,
                user_agent: item.user_agent,
                timeout_secs: item.timeout_secs,
                accept_invalid_certs: false,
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
            source_id: item.id.clone(),
            name: item.name,
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: item.home.filter(|url| is_http_url(url)),
            updated_at_unix_secs: item.updated_secs.filter(|t| *t > 0),
            usage,
            current: current_id.as_deref() == Some(item.id.as_str()),
        });
    }
}

/// Parses Clash Party's `rules/<profile_id>.yaml` (`prepend` / `append` / `delete`) into Verve
/// Merge YAML sequence directives, stripping optional leading `<index>,` rule insertion offsets.
fn parse_party_rules_patch(
    profile_name: &str,
    text: &str,
    notes: &mut Vec<ClientImportNote>,
) -> Option<Mapping> {
    let map = match parse_mapping(text) {
        Ok(map) => map,
        Err(error) => {
            notes.push(ClientImportNote::Unparsable {
                file: format!("rules/{profile_name}"),
                error,
            });
            return None;
        }
    };

    let mut patch = Mapping::new();
    let mut stripped_offsets = false;

    for (src_key, dst_key) in [
        ("prepend", "prepend-rules"),
        ("append", "append-rules"),
        ("delete", "delete-rules"),
    ] {
        let Some(entries) = get(&map, src_key).and_then(Value::as_sequence) else {
            continue;
        };
        let cleaned: Vec<Value> = entries
            .iter()
            .filter_map(|v| {
                let raw = v.as_str()?.trim();
                if raw.is_empty() {
                    return None;
                }
                let (rule, had_offset) = strip_rule_offset_prefix(raw);
                if had_offset {
                    stripped_offsets = true;
                }
                (!rule.is_empty()).then(|| Value::from(rule))
            })
            .collect();
        if !cleaned.is_empty() {
            patch.insert(Value::from(dst_key), Value::Sequence(cleaned));
        }
    }

    if patch.is_empty() {
        return None;
    }

    notes.push(ClientImportNote::SequencesConverted {
        name: profile_name.to_owned(),
    });
    if stripped_offsets {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Clash Party rule entries for `{profile_name}` contained numeric `<index>,` \
                 insertion offsets; indices were stripped when converting to Verve rule directives"
            ),
        });
    }

    Some(patch)
}

/// Strips an optional leading `<digits>,` insertion offset from a Clash Party rule entry.
fn strip_rule_offset_prefix(entry: &str) -> (&str, bool) {
    if let Some((prefix, rest)) = entry.split_once(',')
        && !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_digit())
    {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            return (trimmed, true);
        }
    }
    (entry, false)
}

// -------------------------------------------------------------------------------------------
// mihomo.yaml + config.yaml -> DNS, Network, Preferences, Ignored

fn plan_dns(
    client: ImportClient,
    mihomo: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
) -> Option<DnsConfig> {
    let mut dns_map = get(mihomo, "dns").and_then(Value::as_mapping)?.clone();
    if dns_map.is_empty() {
        return None;
    }

    // Clash Party strips `nameserver-policy` at runtime when `useNameserverPolicy` is `false`.
    if client == ImportClient::ClashParty && get_bool(config, "useNameserverPolicy") == Some(false)
    {
        dns_map.remove(Value::from("nameserver-policy"));
    }

    let hosts_map = get(mihomo, "hosts")
        .and_then(Value::as_mapping)
        .filter(|h| !h.is_empty())
        .cloned()
        .or_else(|| parse_sparkle_config_hosts(config));

    // `controlDns` defaults to `false` in Clash Party and `true` in Sparkle.
    let enabled = get_bool(config, "controlDns").unwrap_or(matches!(client, ImportClient::Sparkle));

    Some(extract_dns_yaml(
        &dns_map,
        hosts_map.as_ref(),
        enabled,
        &current.dns,
    ))
}

/// Converts Sparkle's `config.yaml` `hosts: [{ domain, value }]` sequence into a Mihomo `hosts:`
/// mapping when `mihomo.yaml` does not define one.
fn parse_sparkle_config_hosts(config: &Mapping) -> Option<Mapping> {
    let seq = get(config, "hosts")?.as_sequence()?;
    let mut hosts = Mapping::new();
    for entry in seq.iter().filter_map(Value::as_mapping) {
        let Some(domain) = get_str(entry, "domain") else {
            continue;
        };
        let Some(value) = get(entry, "value") else {
            continue;
        };
        hosts.insert(Value::from(domain), value.clone());
    }
    (!hosts.is_empty()).then_some(hosts)
}

fn plan_network(
    mihomo: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let candidate_port = get_u64(mihomo, "mixed-port").and_then(|port| u16::try_from(port).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    let sys_proxy = get(config, "sysProxy").and_then(Value::as_mapping);
    let tun_map = get(mihomo, "tun").and_then(Value::as_mapping);

    let sys_proxy_on = sys_proxy.and_then(|sp| get_bool(sp, "enable")) == Some(true);
    let tun_on = tun_map.and_then(|tun| get_bool(tun, "enable")) == Some(true);
    let auto_start_on = get_bool(config, "silentStart") == Some(true)
        || get_bool(config, "autoStart") == Some(true);
    if sys_proxy_on || tun_on || auto_start_on {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = sys_proxy
        .and_then(|sp| get(sp, "bypass"))
        .and_then(|val| string_list(val).or_else(|| val.as_str().map(parse_bypass_list)))
        .unwrap_or_else(|| current.system_proxy_bypass.clone());

    let sysproxy_guard_enabled = sys_proxy
        .and_then(|sp| get_bool(sp, "guard"))
        .unwrap_or(current.sysproxy_guard_enabled);

    let tun = tun_map.map_or_else(
        || current.tun.clone(),
        |map| extract_tun_config(map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: get_bool(mihomo, "allow-lan").unwrap_or(current.allow_lan),
        ipv6: get_bool(mihomo, "ipv6").unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled,
        sysproxy_guard_interval_secs: current.sysproxy_guard_interval_secs,
        tun,
    }
}

fn plan_preferences(
    mihomo: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan {
        theme_mode: get_str(config, "appTheme").and_then(normalize_theme_mode),
        ..ClientPreferencesPlan::default()
    };

    if let Some(language) = get_str(config, "language") {
        prefs.locale = normalize_locale_tag(language, notes);
    }

    prefs.hotkeys = plan_hotkeys(config, current, notes);

    let log_level = get_str(mihomo, "log-level").and_then(normalize_log_level);
    let unified_delay = get_bool(mihomo, "unified-delay");
    let auto_close = get_bool(config, "autoCloseConnection");
    let test_url = get_str(config, "delayTestUrl").filter(|url| is_http_url(url));
    let timeout = get_u64(config, "delayTestTimeout").filter(|ms| *ms > 0);
    let sniffer_mode = if get_bool(config, "controlSniff") == Some(true) {
        extract_sniffer_mode(mihomo)
    } else {
        None
    };
    let find_process_mode =
        get_str(mihomo, "find-process-mode").and_then(normalize_find_process_mode_opt);

    if log_level.is_some()
        || unified_delay.is_some()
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

fn plan_hotkeys(
    config: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<HotkeysConfig> {
    let mut used = HashSet::new();
    let mut bindings = Vec::new();

    for (key, target) in PARTY_HOTKEY_KEYS {
        let Some(raw) = get_str(config, key) else {
            continue;
        };
        let Some(canonical) = extract_hotkey_shortcut(raw).filter(|k| !used.contains(k)) else {
            notes.push(ClientImportNote::UnmappedHotkey(format!("{key},{raw}")));
            continue;
        };
        used.insert(canonical.clone());
        bindings.push((target, canonical));
    }

    for key in PARTY_UNMAPPED_HOTKEY_KEYS {
        if let Some(raw) = get_str(config, key) {
            notes.push(ClientImportNote::UnmappedHotkey(format!("{key},{raw}")));
        }
    }

    if bindings.is_empty() {
        return None;
    }
    apply_hotkey_bindings(Some(true), bindings, current)
}

fn ignored_config_keys(config: &Mapping, mihomo: &Mapping) -> Vec<String> {
    const IGNORED_CONFIG: [&str; 9] = [
        "webdavUrl",
        "gistToken",
        "useSubStore",
        "enableMcp",
        "mcpServer",
        "diffWorkDir",
        "controlSniff",
        "customThemes",
        "subStoreHost",
    ];
    let mut ignored = BTreeSet::new();
    for key in IGNORED_CONFIG {
        let active = match get(config, key) {
            Some(Value::Bool(on)) => *on,
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Sequence(list)) => !list.is_empty(),
            Some(Value::Mapping(map)) => !map.is_empty(),
            Some(_) => true,
            None => false,
        };
        if active {
            ignored.insert(key.to_owned());
        }
    }
    if let Some(sp) = get(config, "sysProxy").and_then(Value::as_mapping)
        && get_str(sp, "mode").is_some_and(|m| m.eq_ignore_ascii_case("auto"))
    {
        ignored.insert("sysProxy.mode=auto (PAC)".to_owned());
    }
    if get_bool(config, "controlSniff") != Some(true)
        && get(mihomo, "sniffer")
            .and_then(Value::as_mapping)
            .is_some_and(|m| get_bool(m, "enable") == Some(true))
    {
        ignored.insert("sniffer".to_owned());
    }
    ignored.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_rule_offset_handles_numeric_prefix_and_plain_rules() {
        assert_eq!(
            strip_rule_offset_prefix("0,DOMAIN,a.com,DIRECT"),
            ("DOMAIN,a.com,DIRECT", true)
        );
        assert_eq!(
            strip_rule_offset_prefix("12, IP-CIDR,1.2.3.4/32,PROXY"),
            ("IP-CIDR,1.2.3.4/32,PROXY", true)
        );
        assert_eq!(
            strip_rule_offset_prefix("DOMAIN,a.com,DIRECT"),
            ("DOMAIN,a.com,DIRECT", false)
        );
    }

    #[test]
    fn translate_party_yaml_converts_plus_and_warns_on_bang_and_other_plus() {
        let raw = "\
+rules:
  - DOMAIN,pre.example,DIRECT
rules+:
  - MATCH,PROXY
+proxies:
  - { name: p1, type: direct }
proxies+:
  - { name: p2, type: direct }
+proxy-groups:
  - { name: G1, type: select, proxies: [p1] }
proxy-groups+:
  - { name: G2, type: select, proxies: [p2] }
\"!dns\":
  enable: true
sniffer!:
  enable: false
+fake-ip-filter:
  - '*.lan'
<custom-key>: 42
";
        let map = parse_mapping(raw).unwrap();
        let mut notes = Vec::new();
        let translated = translate_party_yaml_override("TestOv", map, &mut notes);

        assert!(translated.contains_key("prepend-rules"));
        assert!(translated.contains_key("append-rules"));
        assert!(translated.contains_key("prepend-proxies"));
        assert!(translated.contains_key("append-proxies"));
        assert!(translated.contains_key("prepend-proxy-groups"));
        assert!(translated.contains_key("append-proxy-groups"));
        assert!(translated.contains_key("dns"));
        assert!(translated.contains_key("sniffer"));
        assert!(translated.contains_key("fake-ip-filter"));
        assert!(translated.contains_key("custom-key"));

        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(
            notes
                .iter()
                .all(|n| matches!(n, ClientImportNote::PartialMapping { .. }))
        );
    }
}
