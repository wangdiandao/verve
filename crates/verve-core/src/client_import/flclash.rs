//! Parser for FlClash (v0.8.x JSON and v0.9.x+ SQLite live directory / `backup.zip`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::types::ValueRef;
use serde_json::{Map as JsonMap, Value as JsonValue};
use serde_yaml_ng::{Mapping, Value as YamlValue};
use verve_config::{
    DnsConfig, HotkeysConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS, ProfileSource,
    SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    HotkeyTarget, ReadContext, apply_hotkey_bindings, extract_dns_yaml, extract_hotkey_shortcut,
    extract_mixed_port_checked, extract_tun_config, is_age_encrypted, is_http_url,
    meaningful_script, normalize_find_process_mode_opt, normalize_locale_tag, normalize_log_level,
    normalize_theme_mode, open_readonly_sqlite, parse_bypass_list, to_yaml,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

/// FlClash hotkey action names mapped to Verve hotkey actions.
const FLCLASH_HOTKEY_ACTIONS: [(&str, HotkeyTarget); 3] = [
    ("view", HotkeyTarget::Window),
    ("proxy", HotkeyTarget::SystemProxy),
    ("tun", HotkeyTarget::Tun),
];

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    if client != ImportClient::FlClash {
        return Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to flclash parser",
            client.id()
        )));
    }

    let mut plan = ClientImportPlan::new(ImportClient::FlClash, ctx.source_path.clone());
    let loaded_config = load_flclash_config(ctx);
    let config_obj = loaded_config.as_ref().and_then(JsonValue::as_object);

    let current_profile_id = config_obj.and_then(|cfg| json_id_string(cfg.get("currentProfileId")));

    if ctx.reader.exists("database.sqlite") {
        let loaded_sqlite =
            load_v1_sqlite_profiles(ctx, config_obj, current_profile_id.as_deref(), &mut plan);
        if !loaded_sqlite
            && let Some(cfg) = config_obj
            && cfg.get("profiles").is_some()
        {
            plan_v0_profiles(ctx, cfg, current_profile_id.as_deref(), &mut plan);
        }
    } else if let Some(cfg) = config_obj {
        plan_v0_profiles(ctx, cfg, current_profile_id.as_deref(), &mut plan);
    }

    if let Some(cfg) = config_obj {
        let patch = cfg.get("patchClashConfig").and_then(JsonValue::as_object);
        let app_setting = cfg
            .get("appSettingProps")
            .or_else(|| cfg.get("appSetting"))
            .and_then(JsonValue::as_object);
        let network_props = cfg.get("networkProps").and_then(JsonValue::as_object);
        let theme_props = cfg.get("themeProps").and_then(JsonValue::as_object);

        if let Some(patch_obj) = patch {
            plan.dns = plan_flclash_dns(cfg, patch_obj, ctx.current);
        }

        if patch.is_some() || network_props.is_some() || app_setting.is_some() {
            plan.network = Some(plan_flclash_network(
                patch,
                network_props,
                app_setting,
                ctx.current,
                ctx.port_free,
                &mut ctx.notes,
            ));
        }

        let prefs = plan_flclash_preferences(
            cfg,
            patch,
            app_setting,
            theme_props,
            ctx.current,
            &mut ctx.notes,
        );
        plan.preferences = (!prefs.is_empty()).then_some(prefs);

        let ignored = ignored_flclash_settings(cfg, network_props, ctx);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }

    Ok(plan)
}

// -------------------------------------------------------------------------------------------
// Config loading (config.json or shared_preferences.json -> flutter.config)

fn load_flclash_config(ctx: &mut ReadContext<'_>) -> Option<JsonValue> {
    if ctx.reader.exists("config.json") {
        let value = ctx.read_json_value("config.json")?;
        if value.is_object() {
            return Some(value);
        }
        ctx.notes.push(ClientImportNote::Unparsable {
            file: "config.json".into(),
            error: "expected a JSON object".into(),
        });
        return None;
    }

    if !ctx.reader.exists("shared_preferences.json") {
        return None;
    }
    let prefs = ctx.read_json_value("shared_preferences.json")?;
    let Some(prefs_obj) = prefs.as_object() else {
        ctx.notes.push(ClientImportNote::Unparsable {
            file: "shared_preferences.json".into(),
            error: "expected a JSON object".into(),
        });
        return None;
    };

    let mut root = match prefs_obj.get("flutter.config") {
        Some(JsonValue::String(raw)) => match serde_json::from_str::<JsonValue>(raw) {
            Ok(JsonValue::Object(map)) => map,
            Ok(_) => {
                ctx.notes.push(ClientImportNote::Unparsable {
                    file: "shared_preferences.json (flutter.config)".into(),
                    error: "expected a JSON object".into(),
                });
                JsonMap::new()
            }
            Err(err) => {
                ctx.notes.push(ClientImportNote::Unparsable {
                    file: "shared_preferences.json (flutter.config)".into(),
                    error: err.to_string(),
                });
                JsonMap::new()
            }
        },
        Some(JsonValue::Object(map)) => map.clone(),
        _ => JsonMap::new(),
    };

    // Very old pre-v0.8 builds stored clash config in `flutter.clash_config`.
    if !root.contains_key("patchClashConfig")
        && let Some(raw_clash) = prefs_obj.get("flutter.clash_config")
    {
        match raw_clash {
            JsonValue::String(raw) => match serde_json::from_str::<JsonValue>(raw) {
                Ok(val) if val.is_object() => {
                    root.insert("patchClashConfig".into(), val);
                }
                Ok(_) => {
                    ctx.notes.push(ClientImportNote::Unparsable {
                        file: "shared_preferences.json (flutter.clash_config)".into(),
                        error: "expected a JSON object".into(),
                    });
                }
                Err(err) => {
                    ctx.notes.push(ClientImportNote::Unparsable {
                        file: "shared_preferences.json (flutter.clash_config)".into(),
                        error: err.to_string(),
                    });
                }
            },
            JsonValue::Object(_) => {
                root.insert("patchClashConfig".into(), raw_clash.clone());
            }
            _ => {}
        }
    }

    if !root.contains_key("version")
        && let Some(ver) = prefs_obj.get("flutter.version")
    {
        root.insert("version".into(), ver.clone());
    }

    (!root.is_empty()).then_some(JsonValue::Object(root))
}

// -------------------------------------------------------------------------------------------
// v0 JSON profiles, scripts, and rules

fn plan_v0_profiles(
    ctx: &mut ReadContext<'_>,
    cfg: &JsonMap<String, JsonValue>,
    current_profile_id: Option<&str>,
    plan: &mut ClientImportPlan,
) {
    // Load scripts from `scripts[]` or `scriptProps.scripts[]`.
    let mut scripts_by_id: HashMap<String, String> = HashMap::new();
    let scripts_array = cfg
        .get("scripts")
        .and_then(JsonValue::as_array)
        .or_else(|| {
            cfg.get("scriptProps")
                .and_then(JsonValue::as_object)
                .and_then(|sp| sp.get("scripts"))
                .and_then(JsonValue::as_array)
        });
    if let Some(list) = scripts_array {
        for entry in list.iter().filter_map(JsonValue::as_object) {
            if let Some(id) = json_id_string(entry.get("id"))
                && let Some(content) = entry.get("content").and_then(JsonValue::as_str)
            {
                scripts_by_id.insert(id, content.to_owned());
            }
        }
    }

    // Global script if `scriptProps.currentId` is selected.
    if let Some(global_script_id) = cfg
        .get("scriptProps")
        .and_then(JsonValue::as_object)
        .and_then(|sp| json_id_string(sp.get("currentId")))
        && let Some(content) = scripts_by_id.get(&global_script_id)
    {
        plan.global_script = meaningful_script(content);
    }

    // Global rules in v0 (`config.rules[]`).
    if let Some(rules_val) = cfg.get("rules").and_then(JsonValue::as_array) {
        let global_rules = extract_json_rule_list(rules_val, &HashSet::new());
        if !global_rules.is_empty() {
            plan.global_merge = Some(rules_to_prepend_merge(&global_rules));
            ctx.notes.push(ClientImportNote::SequencesConverted {
                name: "Global".into(),
            });
        }
    }

    let Some(profiles) = cfg.get("profiles").and_then(JsonValue::as_array) else {
        return;
    };

    let mut existing = ctx.existing_profiles();
    let mut seen_ids = HashSet::new();

    for item in profiles.iter().filter_map(JsonValue::as_object) {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let name = json_str(item, "label").unwrap_or(&id).to_owned();

        if json_str(item, "type").is_some_and(|t| t.eq_ignore_ascii_case("custom")) {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "FlClash custom profile `{name}` uses internal composition and was skipped"
                ),
            });
            continue;
        }

        if json_str(item, "ageSecretKey")
            .or_else(|| json_str(item, "age_secret_key"))
            .is_some()
        {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("FlClash profile `{name}` is AGE-encrypted and was skipped"),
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

        let file_name = format!("{id}.yaml");
        let yaml = ctx.read_file_in_dir("profiles", &file_name);
        if let Some(text) = yaml.as_deref()
            && is_age_encrypted(text)
        {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("FlClash profile `{name}` is AGE-encrypted and was skipped"),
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

        let (merge_yaml, script) =
            extract_v0_profile_overwrite(&name, item, &scripts_by_id, &mut ctx.notes);

        let auto_update = item
            .get("autoUpdate")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);
        let update_interval_mins = if auto_update {
            item.get("autoUpdateDuration")
                .and_then(json_u64_val)
                .and_then(flclash_v0_duration_to_mins)
        } else {
            None
        };

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };

        let updated_at_unix_secs = item
            .get("lastUpdateDate")
            .and_then(parse_json_timestamp_secs)
            .filter(|t| *t > 0);

        let usage = item
            .get("subscriptionInfo")
            .and_then(JsonValue::as_object)
            .and_then(parse_subscription_info_obj);

        plan.profiles.push(ClientProfilePlan {
            source_id: id.clone(),
            name,
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: None,
            updated_at_unix_secs,
            usage,
            current: current_profile_id == Some(id.as_str()),
        });
    }
}

fn extract_v0_profile_overwrite(
    name: &str,
    item: &JsonMap<String, JsonValue>,
    scripts_by_id: &HashMap<String, String>,
    notes: &mut Vec<ClientImportNote>,
) -> (Option<String>, Option<String>) {
    let Some(overwrite) = item.get("overwrite").and_then(JsonValue::as_object) else {
        return (None, None);
    };
    let kind = json_str(overwrite, "type").unwrap_or("standard");
    let mut merge_yaml = None;
    let mut script = None;

    if kind.eq_ignore_ascii_case("script")
        && let Some(script_id) = overwrite
            .get("scriptOverwrite")
            .and_then(JsonValue::as_object)
            .and_then(|so| json_id_string(so.get("scriptId")))
        && let Some(content) = scripts_by_id.get(&script_id)
    {
        script = meaningful_script(content);
    }

    if let Some(standard) = overwrite
        .get("standardOverwrite")
        .and_then(JsonValue::as_object)
    {
        let disabled: HashSet<String> = standard
            .get("disabledRuleIds")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(|v| json_id_string(Some(v))).collect())
            .unwrap_or_default();
        if let Some(added) = standard.get("addedRules").and_then(JsonValue::as_array) {
            let rules = extract_json_rule_list(added, &disabled);
            if !rules.is_empty() {
                merge_yaml = Some(rules_to_prepend_merge(&rules));
                notes.push(ClientImportNote::SequencesConverted {
                    name: name.to_owned(),
                });
            }
        }
    }

    (merge_yaml, script)
}

// -------------------------------------------------------------------------------------------
// v1 SQLite (`database.sqlite`) profiles, scripts, and rules

struct SqliteProfileRow {
    id: i64,
    kind: String,
    label: Option<String>,
    url: Option<String>,
    age_secret_key: Option<String>,
    last_update_date: Option<i64>,
    script_id: Option<i64>,
    auto_update_duration_millis: Option<u64>,
    subscription_info: Option<String>,
    auto_update: bool,
    order: i64,
}

struct SqliteRuleRow {
    id: i64,
    profile_id: Option<i64>,
    formatted: String,
    order: i64,
}

fn load_v1_sqlite_profiles(
    ctx: &mut ReadContext<'_>,
    config_obj: Option<&JsonMap<String, JsonValue>>,
    current_profile_id: Option<&str>,
    plan: &mut ClientImportPlan,
) -> bool {
    let Some(extracted) = ctx.extract_file("database.sqlite") else {
        return false;
    };
    let conn = match open_readonly_sqlite(extracted.path()) {
        Ok(conn) => conn,
        Err(err) => {
            ctx.notes.push(ClientImportNote::Unparsable {
                file: "database.sqlite".into(),
                error: err.to_string(),
            });
            return false;
        }
    };

    let scripts_ids = read_sqlite_script_ids(&conn);
    let disabled_rules = read_sqlite_disabled_rules(&conn);
    let rule_rows = read_sqlite_rules(&conn);
    let profile_rows = read_sqlite_profiles(&conn);
    drop(conn);
    drop(extracted);

    // Load script bodies from `scripts/<id>.js`.
    let mut scripts_by_id: HashMap<i64, String> = HashMap::new();
    for script_id in scripts_ids {
        let file_name = format!("{script_id}.js");
        if let Some(body) = ctx.read_file_in_dir("scripts", &file_name) {
            scripts_by_id.insert(script_id, body);
        }
    }

    // Check if config designates a global script ID.
    let global_script_id = config_obj
        .and_then(|cfg| {
            cfg.get("scriptProps")
                .and_then(JsonValue::as_object)
                .and_then(|sp| json_id_string(sp.get("currentId")))
                .or_else(|| json_id_string(cfg.get("currentScriptId")))
        })
        .and_then(|s| s.parse::<i64>().ok());
    if let Some(sid) = global_script_id
        && let Some(body) = scripts_by_id.get(&sid)
    {
        plan.global_script = meaningful_script(body);
    }

    // Partition active rules into global (`profile_id == None`) and per-profile.
    let mut global_rules = Vec::new();
    let mut profile_rules: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for rule in rule_rows {
        if disabled_rules.contains(&(rule.profile_id, rule.id)) {
            continue;
        }
        match rule.profile_id {
            None => global_rules.push(rule.formatted),
            Some(pid) => profile_rules.entry(pid).or_default().push(rule.formatted),
        }
    }

    if !global_rules.is_empty() {
        plan.global_merge = Some(rules_to_prepend_merge(&global_rules));
        ctx.notes.push(ClientImportNote::SequencesConverted {
            name: "Global".into(),
        });
    }

    let mut existing = ctx.existing_profiles();

    for row in profile_rows {
        let id_str = row.id.to_string();
        let name = row
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Profile {id_str}"));

        if row.kind.eq_ignore_ascii_case("custom") {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "FlClash custom profile `{name}` uses internal SQLite composition and was skipped"
                ),
            });
            continue;
        }

        if row
            .age_secret_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
        {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("FlClash profile `{name}` is AGE-encrypted and was skipped"),
            });
            continue;
        }

        let is_url_kind = row.kind.eq_ignore_ascii_case("url");
        let raw_url = row
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let remote_url = raw_url
            .as_deref()
            .filter(|u| is_http_url(u))
            .map(str::to_owned);

        if (is_url_kind || raw_url.is_some()) && remote_url.is_none() {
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

        let file_name = format!("{id_str}.yaml");
        let yaml = ctx.read_file_in_dir("profiles", &file_name);
        if let Some(text) = yaml.as_deref()
            && is_age_encrypted(text)
        {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!("FlClash profile `{name}` is AGE-encrypted and was skipped"),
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

        let script = row
            .script_id
            .and_then(|sid| scripts_by_id.get(&sid))
            .and_then(|body| meaningful_script(body));

        let merge_yaml = profile_rules.remove(&row.id).and_then(|rules| {
            if rules.is_empty() {
                None
            } else {
                ctx.notes
                    .push(ClientImportNote::SequencesConverted { name: name.clone() });
                Some(rules_to_prepend_merge(&rules))
            }
        });

        let update_interval_mins = if row.auto_update {
            row.auto_update_duration_millis
                .filter(|ms| *ms > 0)
                .and_then(|ms| u32::try_from((ms / 60_000).max(1)).ok())
        } else {
            None
        };

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };

        let usage = row
            .subscription_info
            .as_deref()
            .and_then(|raw| serde_json::from_str::<JsonValue>(raw).ok())
            .and_then(|v| v.as_object().and_then(parse_subscription_info_obj));

        plan.profiles.push(ClientProfilePlan {
            source_id: id_str.clone(),
            name,
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: None,
            updated_at_unix_secs: row.last_update_date.filter(|t| *t > 0),
            usage,
            current: current_profile_id == Some(id_str.as_str()),
        });
    }

    true
}

fn sqlite_table_columns(conn: &rusqlite::Connection, table: &str) -> HashSet<String> {
    let query = format!("PRAGMA table_info(\"{table}\")");
    let Ok(mut stmt) = conn.prepare(&query) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}

fn read_sqlite_script_ids(conn: &rusqlite::Connection) -> Vec<i64> {
    let cols = sqlite_table_columns(conn, "scripts");
    if !cols.contains("id") {
        return Vec::new();
    }
    let Ok(mut stmt) = conn.prepare("SELECT id FROM scripts") else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0)) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn read_sqlite_disabled_rules(conn: &rusqlite::Connection) -> HashSet<(Option<i64>, i64)> {
    let cols = sqlite_table_columns(conn, "disabled_rules");
    if !cols.contains("rule_id") {
        return HashSet::new();
    }
    let has_pid = cols.contains("profile_id");
    let sql = if has_pid {
        "SELECT profile_id, rule_id FROM disabled_rules"
    } else {
        "SELECT NULL, rule_id FROM disabled_rules"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let pid: Option<i64> = row.get(0)?;
        let rid: i64 = row.get(1)?;
        Ok((pid, rid))
    }) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}

fn read_sqlite_rules(conn: &rusqlite::Connection) -> Vec<SqliteRuleRow> {
    let cols = sqlite_table_columns(conn, "rules");
    if !cols.contains("id") {
        return Vec::new();
    }
    let col_or_null = |name: &str| {
        if cols.contains(name) {
            format!("\"{name}\"")
        } else {
            "NULL".to_owned()
        }
    };
    let sql = format!(
        "SELECT id, {}, {}, {}, {}, {}, {}, {} FROM rules",
        col_or_null("profile_id"),
        col_or_null("rule_action"),
        col_or_null("content"),
        col_or_null("rule_target"),
        col_or_null("rule_provider"),
        col_or_null("no_resolve"),
        col_or_null("order"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: i64 = row.get(0)?;
        let profile_id: Option<i64> = row.get(1)?;
        let action: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        let content: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        let target: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
        let provider: String = row.get::<_, Option<String>>(5)?.unwrap_or_default();
        let no_resolve = row_bool(row, 6).unwrap_or(false);
        let order: i64 = row.get::<_, Option<i64>>(7)?.unwrap_or(id);
        Ok((
            id, profile_id, action, content, target, provider, no_resolve, order,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in rows.flatten() {
        let (id, profile_id, action, content, target, provider, no_resolve, order) = item;
        if let Some(formatted) =
            format_flclash_rule(&action, &content, &target, &provider, no_resolve)
        {
            out.push(SqliteRuleRow {
                id,
                profile_id,
                formatted,
                order,
            });
        }
    }
    out.sort_by_key(|r| (r.order, r.id));
    out
}

fn read_sqlite_profiles(conn: &rusqlite::Connection) -> Vec<SqliteProfileRow> {
    let cols = sqlite_table_columns(conn, "profiles");
    if !cols.contains("id") {
        return Vec::new();
    }
    let col_or_null = |name: &str| {
        if cols.contains(name) {
            format!("\"{name}\"")
        } else {
            "NULL".to_owned()
        }
    };
    let sql = format!(
        "SELECT id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM profiles",
        col_or_null("type"),
        col_or_null("label"),
        col_or_null("url"),
        col_or_null("age_secret_key"),
        col_or_null("last_update_date"),
        col_or_null("script_id"),
        col_or_null("auto_update_duration_millis"),
        col_or_null("subscription_info"),
        col_or_null("auto_update"),
        col_or_null("order"),
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: i64 = row.get(0)?;
        let kind: String = row
            .get::<_, Option<String>>(1)?
            .unwrap_or_else(|| "file".to_owned());
        let label: Option<String> = row.get(2)?;
        let url: Option<String> = row.get(3)?;
        let age_secret_key: Option<String> = row.get(4)?;
        let last_update_date = row_timestamp_secs(row, 5);
        let script_id: Option<i64> = row.get(6)?;
        let auto_update_duration_millis = row
            .get::<_, Option<i64>>(7)?
            .and_then(|v| u64::try_from(v).ok());
        let subscription_info: Option<String> = row.get(8)?;
        let auto_update = row_bool(row, 9).unwrap_or(true);
        let order: i64 = row.get::<_, Option<i64>>(10)?.unwrap_or(id);
        Ok(SqliteProfileRow {
            id,
            kind,
            label,
            url,
            age_secret_key,
            last_update_date,
            script_id,
            auto_update_duration_millis,
            subscription_info,
            auto_update,
            order,
        })
    }) else {
        return Vec::new();
    };

    let mut out: Vec<SqliteProfileRow> = rows.flatten().collect();
    out.sort_by_key(|p| (p.order, p.id));
    out
}

fn row_bool(row: &rusqlite::Row<'_>, idx: usize) -> Option<bool> {
    match row.get_ref(idx).ok()? {
        ValueRef::Integer(n) => Some(n != 0),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            match s.to_ascii_lowercase().as_str() {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                _ => None,
            }
        }
        _ => None,
    }
}

fn row_timestamp_secs(row: &rusqlite::Row<'_>, idx: usize) -> Option<i64> {
    match row.get_ref(idx).ok()? {
        ValueRef::Integer(n) if n > 0 => Some(normalize_unix_secs(n)),
        ValueRef::Real(f) if f > 0.0 => Some(normalize_unix_secs(f as i64)),
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            parse_datetime_unix_secs(s)
        }
        _ => None,
    }
}

fn format_flclash_rule(
    action: &str,
    content: &str,
    target: &str,
    provider: &str,
    no_resolve: bool,
) -> Option<String> {
    let action = action.trim();
    let content = content.trim();
    let target = target.trim();
    let provider = provider.trim();

    let mut base = if action.is_empty() {
        if content.is_empty() {
            return None;
        }
        content.to_owned()
    } else if action.eq_ignore_ascii_case("MATCH") {
        if target.is_empty() {
            return None;
        }
        format!("MATCH,{target}")
    } else {
        let payload = if !content.is_empty() {
            content
        } else {
            provider
        };
        if payload.is_empty() || target.is_empty() {
            return None;
        }
        format!("{action},{payload},{target}")
    };

    if no_resolve && !base.to_ascii_lowercase().ends_with(",no-resolve") {
        base.push_str(",no-resolve");
    }
    Some(base)
}

fn extract_json_rule_list(list: &[JsonValue], disabled_ids: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    for entry in list {
        match entry {
            JsonValue::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
            }
            JsonValue::Object(obj) => {
                if let Some(id) = json_id_string(obj.get("id"))
                    && disabled_ids.contains(&id)
                {
                    continue;
                }
                if let Some(val) = json_str(obj, "value") {
                    out.push(val.to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

fn rules_to_prepend_merge(rules: &[String]) -> String {
    let mut map = Mapping::new();
    let seq = rules.iter().map(|r| YamlValue::String(r.clone())).collect();
    map.insert(YamlValue::from("prepend-rules"), YamlValue::Sequence(seq));
    to_yaml(&map)
}

// -------------------------------------------------------------------------------------------
// DNS, Network, Preferences, Hotkeys

fn plan_flclash_dns(
    cfg: &JsonMap<String, JsonValue>,
    patch: &JsonMap<String, JsonValue>,
    current: &SyncableConfig,
) -> Option<DnsConfig> {
    let dns_obj = patch.get("dns").and_then(JsonValue::as_object)?;
    if dns_obj.is_empty() {
        return None;
    }

    let mut dns_map = json_object_to_yaml_mapping(dns_obj);
    // Normalize Dart camelCase enhanced-mode enum values (`fakeIp` -> `fake-ip`, `redirHost` -> `redir-host`).
    if let Some(YamlValue::String(mode)) = dns_map.get("enhanced-mode") {
        let normalized = match mode.trim() {
            "fakeIp" | "fakeip" | "fake-ip" => Some("fake-ip"),
            "redirHost" | "redirhost" | "redir-host" => Some("redir-host"),
            _ => None,
        };
        if let Some(norm) = normalized {
            dns_map.insert(YamlValue::from("enhanced-mode"), YamlValue::from(norm));
        }
    }

    let hosts_map = patch
        .get("hosts")
        .and_then(JsonValue::as_object)
        .filter(|h| !h.is_empty())
        .map(json_object_to_yaml_mapping);

    // v1 uses `patchClashConfig["dns-override-keys"]` (non-empty array => active);
    // v0 uses root `overrideDns: bool`.
    let enabled = if let Some(keys) = patch.get("dns-override-keys").and_then(JsonValue::as_array) {
        !keys.is_empty()
    } else if let Some(override_dns) = cfg.get("overrideDns").and_then(JsonValue::as_bool) {
        override_dns
    } else {
        dns_obj
            .get("enable")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)
    };

    Some(extract_dns_yaml(
        &dns_map,
        hosts_map.as_ref(),
        enabled,
        &current.dns,
    ))
}

fn plan_flclash_network(
    patch: Option<&JsonMap<String, JsonValue>>,
    network_props: Option<&JsonMap<String, JsonValue>>,
    app_setting: Option<&JsonMap<String, JsonValue>>,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let candidate_port = patch
        .and_then(|p| p.get("mixed-port"))
        .and_then(json_u64_val)
        .and_then(|p| u16::try_from(p).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    let sysproxy_on = network_props
        .and_then(|n| n.get("systemProxy"))
        .and_then(JsonValue::as_bool)
        == Some(true);
    let tun_on = patch
        .and_then(|p| p.get("tun"))
        .and_then(JsonValue::as_object)
        .and_then(|t| t.get("enable"))
        .and_then(JsonValue::as_bool)
        == Some(true);
    let auto_launch_on = app_setting
        .and_then(|a| a.get("autoLaunch"))
        .and_then(JsonValue::as_bool)
        == Some(true);
    if sysproxy_on || tun_on || auto_launch_on {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = network_props
        .and_then(|n| n.get("bypassDomain"))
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

    let tun = build_flclash_tun_mapping(patch).map_or_else(
        || current.tun.clone(),
        |tun_map| extract_tun_config(&tun_map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: patch
            .and_then(|p| p.get("allow-lan"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(current.allow_lan),
        ipv6: patch
            .and_then(|p| p.get("ipv6"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled: current.sysproxy_guard_enabled,
        sysproxy_guard_interval_secs: current.sysproxy_guard_interval_secs,
        tun,
    }
}

fn build_flclash_tun_mapping(patch: Option<&JsonMap<String, JsonValue>>) -> Option<Mapping> {
    let patch = patch?;
    let base_tun = patch.get("tun").and_then(JsonValue::as_object);
    let tun_override = patch.get("tun-override").and_then(JsonValue::as_object);
    if base_tun.is_none() && tun_override.is_none() {
        return None;
    }

    let mut map = base_tun
        .map(json_object_to_yaml_mapping)
        .unwrap_or_default();

    if let Some(ov) = tun_override {
        let override_keys: Option<HashSet<&str>> = patch
            .get("tun-override-keys")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect());
        for (k, v) in ov {
            if v.is_null() {
                continue;
            }
            if override_keys
                .as_ref()
                .is_none_or(|keys| keys.is_empty() || keys.contains(k.as_str()))
            {
                map.insert(YamlValue::from(k.as_str()), json_to_yaml(v));
            }
        }
    }

    Some(map)
}

fn plan_flclash_preferences(
    cfg: &JsonMap<String, JsonValue>,
    patch: Option<&JsonMap<String, JsonValue>>,
    app_setting: Option<&JsonMap<String, JsonValue>>,
    theme_props: Option<&JsonMap<String, JsonValue>>,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan::default();

    if let Some(theme) = theme_props {
        prefs.theme_mode = json_str(theme, "themeMode").and_then(normalize_theme_mode);
        prefs.theme_seed_color = theme
            .get("primaryColor")
            .and_then(parse_flclash_primary_color);
    }

    if let Some(locale) = app_setting.and_then(|a| json_str(a, "locale")) {
        prefs.locale = normalize_locale_tag(locale, notes);
    }

    prefs.hotkeys = plan_flclash_hotkeys(cfg, current, notes);

    let log_level = patch
        .and_then(|p| json_str(p, "log-level"))
        .and_then(normalize_log_level);
    let unified_delay = patch
        .and_then(|p| p.get("unified-delay"))
        .and_then(JsonValue::as_bool);
    let auto_close = app_setting
        .and_then(|a| a.get("closeConnections"))
        .and_then(JsonValue::as_bool);
    let test_url = patch
        .and_then(|p| json_str(p, "test-url"))
        .or_else(|| app_setting.and_then(|a| json_str(a, "testUrl")))
        .filter(|url| is_http_url(url));
    let timeout = app_setting
        .and_then(|a| a.get("delayTestTimeout"))
        .and_then(json_u64_val)
        .filter(|ms| *ms > 0);

    let sniffer_mode = patch
        .and_then(|p| p.get("sniffer"))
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
    let find_process_mode = patch
        .and_then(|p| json_str(p, "find-process-mode"))
        .and_then(normalize_find_process_mode_opt);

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

fn plan_flclash_hotkeys(
    cfg: &JsonMap<String, JsonValue>,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<HotkeysConfig> {
    let list = cfg.get("hotKeyActions").and_then(JsonValue::as_array)?;
    let mut used: HashSet<String> = HashSet::new();
    let mut bindings = Vec::new();
    let mut saw_configured = false;

    for entry in list.iter().filter_map(JsonValue::as_object) {
        let action = json_str(entry, "action").unwrap_or("unknown");
        let key_code = entry
            .get("key")
            .and_then(json_u64_val)
            .filter(|code| *code > 0);
        let modifiers: Vec<&str> = entry
            .get("modifiers")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
            .unwrap_or_default();

        // FlClash stores unbound slots with `key: null` and `modifiers: []`.
        if key_code.is_none() && modifiers.is_empty() {
            continue;
        }
        saw_configured = true;

        let target = FLCLASH_HOTKEY_ACTIONS
            .iter()
            .find(|(name, _)| *name == action)
            .map(|(_, target)| *target);
        let key_name = key_code.and_then(usb_hid_usage_to_key_name);
        let mapped_mods: Option<Vec<&'static str>> = modifiers
            .iter()
            .map(|m| match m.trim().to_ascii_lowercase().as_str() {
                "control" | "ctrl" => Some("Ctrl"),
                "alt" => Some("Alt"),
                "shift" => Some("Shift"),
                "meta" | "win" | "super" => Some("Win"),
                _ => None,
            })
            .collect();

        let shortcut = match (target, key_name, mapped_mods) {
            (Some(target), Some(key_name), Some(mut mods)) if !mods.is_empty() => {
                mods.push(key_name.as_str());
                extract_hotkey_shortcut(&mods.join("+")).map(|s| (target, s))
            }
            _ => None,
        };

        let Some((target, key)) = shortcut.filter(|(_, key)| !used.contains(key)) else {
            let desc = match key_code {
                Some(code) => format!("{action} (0x{code:08X})"),
                None => action.to_owned(),
            };
            notes.push(ClientImportNote::UnmappedHotkey(desc));
            continue;
        };
        used.insert(key.clone());
        bindings.push((target, key));
    }

    if !saw_configured || bindings.is_empty() {
        return None;
    }
    apply_hotkey_bindings(Some(true), bindings, current)
}

/// Maps common Flutter `PhysicalKeyboardKey.usbHidUsage` codes to Verve key tokens:
/// - `0x00070004..=0x0007001D` -> `A`..`Z`
/// - `0x0007001E..=0x00070026` -> `1`..`9`, `0x00070027` -> `0`
/// - `0x0007003A..=0x00070045` -> `F1`..`F12`
fn usb_hid_usage_to_key_name(usage: u64) -> Option<String> {
    match usage {
        0x0007_0004..=0x0007_001D => {
            let ch = (b'A' + (usage - 0x0007_0004) as u8) as char;
            Some(ch.to_string())
        }
        0x0007_001E..=0x0007_0026 => {
            let ch = (b'1' + (usage - 0x0007_001E) as u8) as char;
            Some(ch.to_string())
        }
        0x0007_0027 => Some("0".into()),
        0x0007_003A..=0x0007_0045 => {
            let n = (usage - 0x0007_003A) + 1;
            Some(format!("F{n}"))
        }
        _ => None,
    }
}

fn ignored_flclash_settings(
    cfg: &JsonMap<String, JsonValue>,
    network_props: Option<&JsonMap<String, JsonValue>>,
    ctx: &ReadContext<'_>,
) -> Vec<String> {
    let mut ignored = BTreeSet::new();
    if let Some(dav) = cfg
        .get("davProps")
        .or_else(|| cfg.get("dav"))
        .and_then(JsonValue::as_object)
        && (json_str(dav, "uri").is_some() || json_str(dav, "url").is_some())
    {
        ignored.insert("webdav".to_owned());
    }
    if let Some(net) = network_props {
        if net.get("pacMode").and_then(JsonValue::as_bool) == Some(true) {
            ignored.insert("pacMode".to_owned());
        }
        if net.get("appendSystemDns").and_then(JsonValue::as_bool) == Some(true) {
            ignored.insert("appendSystemDns".to_owned());
        }
    }
    if ctx
        .reader
        .list_files_in_dir("providers/rules")
        .is_ok_and(|f| !f.is_empty())
    {
        ignored.insert("providers/rules".to_owned());
    }
    ignored.into_iter().collect()
}

// -------------------------------------------------------------------------------------------
// Value & timestamp helpers

fn json_str<'a>(map: &'a JsonMap<String, JsonValue>, key: &str) -> Option<&'a str> {
    map.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_id_string(val: Option<&JsonValue>) -> Option<String> {
    let val = val?;
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(n) = val.as_i64() {
        return Some(n.to_string());
    }
    if let Some(n) = val.as_u64() {
        return Some(n.to_string());
    }
    None
}

fn json_u64_val(val: &JsonValue) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()))
}

fn parse_flclash_primary_color(val: &JsonValue) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        let c = u32::try_from(n).ok()?;
        return Some(if c <= 0x00FF_FFFF { 0xFF00_0000 | c } else { c });
    }
    if let Some(n) = val.as_i64() {
        let c = i32::try_from(n).ok()? as u32;
        return Some(if c <= 0x00FF_FFFF { 0xFF00_0000 | c } else { c });
    }
    None
}

fn parse_subscription_info_obj(
    obj: &JsonMap<String, JsonValue>,
) -> Option<(u64, u64, Option<u64>, Option<i64>)> {
    let upload = obj.get("upload").and_then(json_u64_val).unwrap_or(0);
    let download = obj.get("download").and_then(json_u64_val).unwrap_or(0);
    let total = obj.get("total").and_then(json_u64_val).filter(|t| *t > 0);
    let expire = obj
        .get("expire")
        .and_then(parse_json_timestamp_secs)
        .filter(|e| *e > 0);
    if upload == 0 && download == 0 && total.is_none() && expire.is_none() {
        return None;
    }
    Some((upload, download, total, expire))
}

fn flclash_v0_duration_to_mins(raw: u64) -> Option<u32> {
    if raw == 0 {
        return None;
    }
    // Dart Duration serializes in microseconds (1 day = 86_400_000_000).
    // Accept millisecond values (1 hour = 3_600_000, 1 day = 86_400_000) as well.
    let mins = if raw >= 1_000_000_000 {
        (raw / 60_000_000).max(1)
    } else if raw >= 60_000 {
        (raw / 60_000).max(1)
    } else {
        raw
    };
    u32::try_from(mins).ok()
}

fn parse_json_timestamp_secs(val: &JsonValue) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return (n > 0).then(|| normalize_unix_secs(n));
    }
    if let Some(n) = val.as_u64() {
        return i64::try_from(n)
            .ok()
            .filter(|v| *v > 0)
            .map(normalize_unix_secs);
    }
    val.as_str().and_then(parse_datetime_unix_secs)
}

fn normalize_unix_secs(n: i64) -> i64 {
    if n >= 10_000_000_000 { n / 1_000 } else { n }
}

fn parse_datetime_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    if let Ok(n) = s.parse::<i64>() {
        return (n > 0).then(|| normalize_unix_secs(n));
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
        .strip_prefix('T')
        .or_else(|| rest.strip_prefix('t'))
        .or_else(|| rest.strip_prefix(' '))?;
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
    fn usb_hid_usage_maps_letters_digits_and_function_keys() {
        assert_eq!(usb_hid_usage_to_key_name(0x0007_0004).as_deref(), Some("A"));
        assert_eq!(usb_hid_usage_to_key_name(0x0007_0019).as_deref(), Some("V"));
        assert_eq!(usb_hid_usage_to_key_name(0x0007_001D).as_deref(), Some("Z"));
        assert_eq!(usb_hid_usage_to_key_name(0x0007_001E).as_deref(), Some("1"));
        assert_eq!(usb_hid_usage_to_key_name(0x0007_0027).as_deref(), Some("0"));
        assert_eq!(
            usb_hid_usage_to_key_name(0x0007_003A).as_deref(),
            Some("F1")
        );
        assert_eq!(
            usb_hid_usage_to_key_name(0x0007_0045).as_deref(),
            Some("F12")
        );
        assert_eq!(usb_hid_usage_to_key_name(0x0007_0029), None);
    }

    #[test]
    fn iso_datetime_and_date_parse_to_unix_secs() {
        assert_eq!(parse_datetime_unix_secs("1970-01-01"), Some(0));
        assert_eq!(
            parse_datetime_unix_secs("2025-01-01T00:00:00Z"),
            Some(1_735_689_600)
        );
        assert_eq!(
            parse_datetime_unix_secs("2025-01-01T08:00:00.123+08:00"),
            Some(1_735_689_600)
        );
        assert_eq!(parse_datetime_unix_secs("2026-01-中"), None);
        assert_eq!(parse_datetime_unix_secs("2026-01-02 12:34:中"), None);
        assert_eq!(parse_datetime_unix_secs("2026-01-02 12:34:56+🚀"), None);
    }
}
