//! Parser for GUI.for.Clash (`GUI-for-Cores/GUI.for.Clash`).

use std::collections::{BTreeSet, HashSet};

use serde_yaml_ng::{Mapping, Value};
use verve_config::{
    DnsConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS, ProfileSource, SyncableConfig,
};

use crate::error::CoreError;

use super::common::{
    ReadContext, extract_dns_yaml, extract_mixed_port_checked, extract_sniffer_mode,
    extract_tun_config, get, get_bool, get_str, get_string_or_number, get_u64, is_http_url,
    meaningful_merge, normalize_find_process_mode_opt, normalize_locale_tag, normalize_log_level,
    normalize_theme_mode, parse_bypass_list, parse_css_color_argb, parse_mapping, to_yaml,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    if client != ImportClient::GuiForClash {
        return Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to gui_for_clash parser",
            client.id()
        )));
    }

    let user_yaml = ctx.read_yaml_mapping("user.yaml");
    let profiles_val = ctx.read_yaml_value("profiles.yaml");
    let subscribes_val = ctx.read_yaml_value("subscribes.yaml");

    let mut plan = ClientImportPlan::new(ImportClient::GuiForClash, ctx.source_path.clone());

    let active_profile_id = user_yaml
        .as_ref()
        .and_then(|u| get(u, "kernel").and_then(Value::as_mapping))
        .and_then(|k| get_string_or_number(k, "profile"));

    let active_profile = select_active_profile(
        profiles_val.as_ref(),
        active_profile_id.as_deref(),
        &mut ctx.notes,
    );

    let default_user_agent = user_yaml
        .as_ref()
        .and_then(|u| get_str(u, "userAgent"))
        .map(str::to_owned);

    plan_gfc_profiles(
        ctx,
        subscribes_val.as_ref(),
        active_profile,
        default_user_agent.as_deref(),
        &mut plan,
    );

    if let Some(profile) = active_profile {
        let profile_name = get_str(profile, "name")
            .or_else(|| get_str(profile, "id"))
            .unwrap_or("GUI.for.Clash Profile")
            .to_owned();

        plan_gfc_overrides(profile, &profile_name, &mut plan, &mut ctx.notes);

        if let Some(dns_cfg) = get(profile, "dnsConfig").and_then(Value::as_mapping) {
            plan.dns = plan_gfc_dns(dns_cfg, ctx.current, &mut ctx.notes);
        }

        note_gfc_composition_sections(profile, &profile_name, &mut ctx.notes);
    }

    if user_yaml.is_some() || active_profile.is_some() {
        plan.network = Some(plan_gfc_network(
            user_yaml.as_ref(),
            active_profile,
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));

        let prefs = plan_gfc_preferences(
            user_yaml.as_ref(),
            active_profile,
            ctx.current,
            &mut ctx.notes,
        );
        plan.preferences = (!prefs.is_empty()).then_some(prefs);
    }

    note_gfc_auxiliary_files(ctx, user_yaml.as_ref());

    Ok(plan)
}

// -------------------------------------------------------------------------------------------
// Active profile selection from `profiles.yaml`

fn select_active_profile<'a>(
    profiles_val: Option<&'a Value>,
    active_id: Option<&str>,
    notes: &mut Vec<ClientImportNote>,
) -> Option<&'a Mapping> {
    let val = profiles_val?;
    if val.is_null() {
        return None;
    }
    let Some(seq) = val.as_sequence() else {
        notes.push(ClientImportNote::Unparsable {
            file: "profiles.yaml".into(),
            error: "expected a YAML sequence of profiles".into(),
        });
        return None;
    };
    let mappings: Vec<&Mapping> = seq.iter().filter_map(Value::as_mapping).collect();
    if let Some(target_id) = active_id
        && let Some(found) = mappings
            .iter()
            .copied()
            .find(|m| get_string_or_number(m, "id").as_deref() == Some(target_id))
    {
        return Some(found);
    }
    mappings.first().copied()
}

// -------------------------------------------------------------------------------------------
// Profiles (`subscribes.yaml` + compiled `mihomo/config.yaml` fallback)

fn plan_gfc_profiles(
    ctx: &mut ReadContext<'_>,
    subscribes_val: Option<&Value>,
    active_profile: Option<&Mapping>,
    default_user_agent: Option<&str>,
    plan: &mut ClientImportPlan,
) {
    let mut existing = ctx.existing_profiles();
    let mut seen_ids = HashSet::new();
    let mut http_imported = 0usize;
    let mut has_non_http_subs = false;

    if let Some(val) = subscribes_val
        && !val.is_null()
    {
        match val.as_sequence() {
            Some(seq) => {
                for sub in seq.iter().filter_map(Value::as_mapping) {
                    let Some(id) = get_string_or_number(sub, "id") else {
                        continue;
                    };
                    if !seen_ids.insert(id.clone()) {
                        continue;
                    }
                    let name = get_str(sub, "name").unwrap_or(&id).to_owned();
                    let kind = get_str(sub, "type").unwrap_or("Http").to_ascii_lowercase();

                    if let Some(script) = get_str(sub, "script")
                        && !is_default_gfc_subscribe_script(script)
                    {
                        ctx.notes.push(ClientImportNote::IncompatibleScript {
                            name: name.clone(),
                            reason: "GUI.for.Clash subscription `onSubscribe` script is incompatible with Verve".into(),
                        });
                    }

                    let has_filters = [
                        "include",
                        "exclude",
                        "includeProtocol",
                        "excludeProtocol",
                        "proxyPrefix",
                    ]
                    .into_iter()
                    .any(|k| get_str(sub, k).is_some());
                    if has_filters {
                        ctx.notes.push(ClientImportNote::PartialMapping {
                            detail: format!(
                                "GUI.for.Clash node filter/prefix rules on subscription `{name}` are not supported by Verve"
                            ),
                        });
                    }

                    if kind != "http" {
                        has_non_http_subs = true;
                        continue;
                    }

                    let Some(url) = get_str(sub, "url")
                        .filter(|u| is_http_url(u))
                        .map(str::to_owned)
                    else {
                        ctx.notes
                            .push(ClientImportNote::LocalProfileSkipped { name });
                        continue;
                    };
                    if existing.has_remote_url(&url) {
                        ctx.notes
                            .push(ClientImportNote::ProfileAlreadyPresent { name });
                        continue;
                    }

                    // `subscribes/<id>.yaml` only stores `{ proxies: [...] }` without groups or rules,
                    // so remote subscriptions must be refreshed from their URL after import.
                    ctx.notes
                        .push(ClientImportNote::RemoteProfileNeedsRefresh { name: name.clone() });

                    let user_agent = extract_sub_user_agent(sub)
                        .or_else(|| default_user_agent.map(str::to_owned));
                    let web_page_url = get_str(sub, "website")
                        .filter(|u| is_http_url(u))
                        .map(str::to_owned);
                    let updated_at_unix_secs = get_u64(sub, "updateTime")
                        .filter(|t| *t > 0)
                        .and_then(|t| i64::try_from(ms_to_unix_secs(t)).ok());
                    let usage = extract_gfc_usage(sub);

                    plan.profiles.push(ClientProfilePlan {
                        source_id: id,
                        name,
                        source: ProfileSource::Remote {
                            url,
                            update_interval_mins: None,
                            use_proxy: false,
                            user_agent,
                            timeout_secs: None,
                            accept_invalid_certs: false,
                        },
                        yaml: None,
                        merge_yaml: None,
                        script: None,
                        web_page_url,
                        updated_at_unix_secs,
                        usage,
                        current: http_imported == 0,
                    });
                    http_imported += 1;
                }
            }
            None => {
                ctx.notes.push(ClientImportNote::Unparsable {
                    file: "subscribes.yaml".into(),
                    error: "expected a YAML sequence of subscriptions".into(),
                });
            }
        }
    }

    // Import compiled `mihomo/config.yaml` as a local profile when `File`/`Manual` subscriptions
    // are present or when no `Http` subscriptions were imported.
    if has_non_http_subs || http_imported == 0 {
        if let Some(compiled_yaml) = ctx.read_text("mihomo/config.yaml")
            && !compiled_yaml.trim().is_empty()
        {
            let name = active_profile
                .and_then(|p| get_str(p, "name"))
                .unwrap_or("GUI.for.Clash")
                .to_owned();
            if existing.has_local_content(&compiled_yaml) {
                ctx.notes
                    .push(ClientImportNote::ProfileAlreadyPresent { name });
            } else {
                if compiled_yaml.contains("../subscribes/")
                    || compiled_yaml.contains("../rulesets/")
                    || compiled_yaml.contains("..\\subscribes\\")
                    || compiled_yaml.contains("..\\rulesets\\")
                {
                    ctx.notes.push(ClientImportNote::PartialMapping {
                        detail: "GUI.for.Clash `mihomo/config.yaml` references relative `../subscribes/` or `../rulesets/` file providers that cannot be resolved outside GUI.for.Clash".into(),
                    });
                }
                plan.profiles.push(ClientProfilePlan {
                    source_id: "mihomo-config".into(),
                    name,
                    source: ProfileSource::Local,
                    yaml: Some(compiled_yaml),
                    merge_yaml: None,
                    script: None,
                    web_page_url: None,
                    updated_at_unix_secs: ctx.reader.file_modified_unix_secs("mihomo/config.yaml"),
                    usage: None,
                    current: http_imported == 0,
                });
            }
        } else if has_non_http_subs {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: "GUI.for.Clash `File`/`Manual` subscriptions only store node lists without proxy groups or rules and no compiled `mihomo/config.yaml` was found".into(),
            });
        }
    }
}

fn extract_sub_user_agent(sub: &Mapping) -> Option<String> {
    let header = get(sub, "header").and_then(Value::as_mapping)?;
    let req = get(header, "request").and_then(Value::as_mapping)?;
    for (k, v) in req {
        if let Some(key) = k.as_str()
            && key.eq_ignore_ascii_case("user-agent")
            && let Some(val) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn extract_gfc_usage(sub: &Mapping) -> Option<(u64, u64, Option<u64>, Option<i64>)> {
    let upload = get_u64(sub, "upload").unwrap_or(0);
    let download = get_u64(sub, "download").unwrap_or(0);
    let total = get_u64(sub, "total").filter(|t| *t > 0);
    let expire = get_u64(sub, "expire")
        .filter(|e| *e > 0)
        .and_then(|e| i64::try_from(ms_to_unix_secs(e)).ok());
    if upload == 0 && download == 0 && total.is_none() && expire.is_none() {
        return None;
    }
    Some((upload, download, total, expire))
}

/// Converts GUI.for.Clash millisecond timestamps (`Date.now()`, `userInfo.expire * 1000`) to Unix seconds.
fn ms_to_unix_secs(raw: u64) -> u64 {
    if raw >= 10_000_000_000 {
        raw / 1_000
    } else {
        raw
    }
}

// -------------------------------------------------------------------------------------------
// Mixin & Script overrides

fn plan_gfc_overrides(
    profile: &Mapping,
    profile_name: &str,
    plan: &mut ClientImportPlan,
    notes: &mut Vec<ClientImportNote>,
) {
    if let Some(mixin) = get(profile, "mixinConfig").and_then(Value::as_mapping)
        && let Some(raw_config) = get_str(mixin, "config")
        && let Some(meaningful) = meaningful_merge(raw_config)
    {
        let priority = get_str(mixin, "priority")
            .unwrap_or("mixin")
            .to_ascii_lowercase();
        let format = get_str(mixin, "format")
            .unwrap_or("yaml")
            .to_ascii_lowercase();

        if priority == "gui" {
            notes.push(ClientImportNote::PartialMapping {
                detail: "GUI.for.Clash `mixinConfig` uses `priority: gui` (reverse precedence), which is not supported by Verve; skipped".into(),
            });
        } else if format == "json" {
            match parse_mapping(&meaningful) {
                Ok(map) if !map.is_empty() => plan.global_merge = Some(to_yaml(&map)),
                Ok(_) => {}
                Err(error) => notes.push(ClientImportNote::Unparsable {
                    file: format!("{profile_name} (mixinConfig)"),
                    error,
                }),
            }
        } else {
            plan.global_merge = Some(meaningful);
        }
    }

    if let Some(script_cfg) = get(profile, "scriptConfig").and_then(Value::as_mapping)
        && let Some(code) = get_str(script_cfg, "code")
        && !is_default_gfc_generate_script(code)
    {
        notes.push(ClientImportNote::IncompatibleScript {
            name: profile_name.to_owned(),
            reason: "GUI.for.Clash uses `async onGenerate(config)` which is incompatible with Verve's synchronous `function main(config)`".into(),
        });
    }
}

fn strip_js_comments_and_ws(code: &str) -> String {
    code.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn is_default_gfc_generate_script(code: &str) -> bool {
    let compact = strip_js_comments_and_ws(code);
    if compact.is_empty() {
        return true;
    }
    matches!(
        compact.as_str(),
        "constonGenerate=async(config)=>{returnconfig}"
            | "constonGenerate=async(config)=>{returnconfig;}"
            | "constonGenerate=async(config)=>{returnconfig};"
            | "constonGenerate=async(config)=>{returnconfig;};"
            | "constonGenerate=async(config,metadata)=>{returnconfig}"
            | "constonGenerate=async(config,metadata)=>{returnconfig;}"
            | "constonGenerate=async(config,metadata)=>{returnconfig};"
            | "constonGenerate=async(config,metadata)=>{returnconfig;};"
            | "asyncfunctiononGenerate(config){returnconfig}"
            | "asyncfunctiononGenerate(config){returnconfig;}"
            | "functiononGenerate(config){returnconfig}"
            | "functiononGenerate(config){returnconfig;}"
    )
}

fn is_default_gfc_subscribe_script(code: &str) -> bool {
    let compact = strip_js_comments_and_ws(code);
    if compact.is_empty() {
        return true;
    }
    matches!(
        compact.as_str(),
        "constonSubscribe=async(proxies,subscription)=>{returnproxies}"
            | "constonSubscribe=async(proxies,subscription)=>{returnproxies;}"
            | "constonSubscribe=async(proxies,subscription)=>{returnproxies};"
            | "constonSubscribe=async(proxies,subscription)=>{returnproxies;};"
            | "constonSubscribe=async(proxies)=>{returnproxies}"
            | "constonSubscribe=async(proxies)=>{returnproxies;}"
    )
}

// -------------------------------------------------------------------------------------------
// DNS (`dnsConfig`)

fn plan_gfc_dns(
    dns_cfg: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<DnsConfig> {
    let mut cleaned = Mapping::new();
    let mut has_gfc_refs = false;

    for (key, value) in dns_cfg {
        let Some(k) = key.as_str() else {
            continue;
        };
        // Strip `hosts` from inside `dnsConfig` (invalid inside Mihomo `dns:`).
        if k == "hosts" || value.is_null() {
            continue;
        }
        if k == "listen"
            && let Some(s) = value.as_str()
            && s.trim().is_empty()
        {
            continue;
        }

        if k == "nameserver-policy" {
            if let Some(policy_map) = value.as_mapping() {
                let mut out_policy = Mapping::new();
                for (pk, pv) in policy_map {
                    if let Some(pk_str) = pk.as_str()
                        && (pk_str.contains("rule-set:") || pk_str.contains('#'))
                    {
                        has_gfc_refs = true;
                    }
                    match pv {
                        Value::String(s) => {
                            let items: Vec<Value> = s
                                .split(',')
                                .map(str::trim)
                                .filter(|entry| !entry.is_empty())
                                .map(|entry| {
                                    if entry.contains('#') {
                                        has_gfc_refs = true;
                                    }
                                    Value::String(entry.to_owned())
                                })
                                .collect();
                            if !items.is_empty() {
                                out_policy.insert(pk.clone(), Value::Sequence(items));
                            }
                        }
                        Value::Sequence(seq) if !seq.is_empty() => {
                            for item in seq {
                                if let Some(s) = item.as_str()
                                    && s.contains('#')
                                {
                                    has_gfc_refs = true;
                                }
                            }
                            out_policy.insert(pk.clone(), Value::Sequence(seq.clone()));
                        }
                        _ => {}
                    }
                }
                if !out_policy.is_empty() {
                    cleaned.insert(Value::from("nameserver-policy"), Value::Mapping(out_policy));
                }
            }
            continue;
        }

        if k == "fake-ip-filter"
            && let Some(seq) = value.as_sequence()
        {
            for item in seq {
                if let Some(s) = item.as_str()
                    && (s.contains("rule-set:") || s.contains('#'))
                {
                    has_gfc_refs = true;
                }
            }
        }

        match value {
            Value::Sequence(seq) if seq.is_empty() => continue,
            Value::Mapping(map) if map.is_empty() => continue,
            _ => {
                cleaned.insert(key.clone(), value.clone());
            }
        }
    }

    if cleaned.is_empty() {
        return None;
    }

    if has_gfc_refs {
        notes.push(ClientImportNote::PartialMapping {
            detail: "GUI.for.Clash DNS config references `rule-set:` or `#Group` tags that may need adjustment in Verve".into(),
        });
    }

    let enabled = get_bool(dns_cfg, "enable").unwrap_or(false);
    Some(extract_dns_yaml(&cleaned, None, enabled, &current.dns))
}

// -------------------------------------------------------------------------------------------
// Network & Preferences

fn plan_gfc_network(
    user: Option<&Mapping>,
    profile: Option<&Mapping>,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let general = profile.and_then(|p| get(p, "generalConfig").and_then(Value::as_mapping));
    let tun_cfg = profile.and_then(|p| get(p, "tunConfig").and_then(Value::as_mapping));

    let candidate_port = general
        .and_then(|g| get_u64(g, "mixed-port"))
        .and_then(|p| u16::try_from(p).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    let sysproxy_on = user.and_then(|u| get_bool(u, "autoSetSystemProxy")) == Some(true);
    let tun_on = tun_cfg.and_then(|t| get_bool(t, "enable")) == Some(true);
    if sysproxy_on || tun_on {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = user
        .and_then(|u| get_str(u, "proxyBypassList"))
        .map_or_else(|| current.system_proxy_bypass.clone(), parse_bypass_list);

    let tun = tun_cfg.map_or_else(
        || current.tun.clone(),
        |tun_map| extract_tun_config(tun_map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: general
            .and_then(|g| get_bool(g, "allow-lan"))
            .unwrap_or(current.allow_lan),
        ipv6: general
            .and_then(|g| get_bool(g, "ipv6"))
            .unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled: current.sysproxy_guard_enabled,
        sysproxy_guard_interval_secs: current.sysproxy_guard_interval_secs,
        tun,
    }
}

fn plan_gfc_preferences(
    user: Option<&Mapping>,
    profile: Option<&Mapping>,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan::default();

    if let Some(u) = user {
        prefs.theme_mode = get_str(u, "theme").and_then(normalize_theme_mode);
        if let Some(lang) = get_str(u, "lang") {
            prefs.locale = normalize_locale_tag(lang, notes);
        }
        prefs.theme_seed_color = extract_gfc_theme_color(u);
    }

    let general = profile.and_then(|p| get(p, "generalConfig").and_then(Value::as_mapping));
    let advanced = profile.and_then(|p| get(p, "advancedConfig").and_then(Value::as_mapping));
    let kernel = user.and_then(|u| get(u, "kernel").and_then(Value::as_mapping));

    let log_level = general
        .and_then(|g| get_str(g, "log-level"))
        .and_then(normalize_log_level);
    let unified_delay = advanced.and_then(|a| get_bool(a, "unified-delay"));
    let auto_close = kernel.and_then(|k| get_bool(k, "autoClose"));
    let test_url = kernel
        .and_then(|k| get_str(k, "testUrl"))
        .filter(|url| is_http_url(url));
    let timeout = kernel
        .and_then(|k| get_u64(k, "testTimeout"))
        .filter(|ms| *ms > 0);

    let sniffer_mode = advanced.and_then(extract_sniffer_mode);
    let find_process_mode = advanced
        .and_then(|a| get_str(a, "find-process-mode"))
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

fn extract_gfc_theme_color(user: &Mapping) -> Option<u32> {
    let color = get_str(user, "color").map(str::to_ascii_lowercase);
    let primary = get_str(user, "primaryColor").and_then(parse_css_color_argb);
    match color.as_deref() {
        Some("default") => None,
        Some("green") => Some(0xFF0A_8043),
        Some("purple") => Some(0xFF7C_3AED),
        Some("custom") | None => primary,
        Some(_) => primary,
    }
}

// -------------------------------------------------------------------------------------------
// Composition & auxiliary file notes

fn note_gfc_composition_sections(
    profile: &Mapping,
    profile_name: &str,
    notes: &mut Vec<ClientImportNote>,
) {
    let has_groups = get(profile, "proxyGroupsConfig")
        .and_then(Value::as_sequence)
        .is_some_and(|s| !s.is_empty());
    let has_rules = get(profile, "rulesConfig")
        .and_then(Value::as_sequence)
        .is_some_and(|seq| {
            seq.iter().any(|entry| {
                entry
                    .as_mapping()
                    .and_then(|m| get_str(m, "type"))
                    .is_none_or(|t| !t.eq_ignore_ascii_case("InsertionPoint"))
            })
        });
    if has_groups || has_rules {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "GUI.for.Clash GUI-composed proxy groups/rules in profile `{profile_name}` cannot be losslessly migrated as dynamic templates"
            ),
        });
    }
}

fn note_gfc_auxiliary_files(ctx: &mut ReadContext<'_>, user: Option<&Mapping>) {
    if let Some(val) = ctx.read_yaml_value("rulesets.yaml")
        && val.as_sequence().is_some_and(|s| !s.is_empty())
    {
        ctx.notes.push(ClientImportNote::PartialMapping {
            detail: "GUI.for.Clash `rulesets.yaml` entries are not imported into Verve".into(),
        });
    }
    if let Some(val) = ctx.read_yaml_value("plugins.yaml")
        && val.as_sequence().is_some_and(|s| !s.is_empty())
    {
        ctx.notes.push(ClientImportNote::PartialMapping {
            detail: "GUI.for.Clash `plugins.yaml` Wails plugins are incompatible with Verve".into(),
        });
    }

    let mut ignored = BTreeSet::new();
    if let Some(val) = ctx.read_yaml_value("scheduledtasks.yaml")
        && val.as_sequence().is_some_and(|s| !s.is_empty())
    {
        ignored.insert("scheduledtasks.yaml".to_owned());
    }
    if let Some(u) = user {
        for key in [
            "autoSetSystemDNS",
            "requestProxyMode",
            "rollingRelease",
            "githubApiToken",
            "pluginSettings",
        ] {
            let active = match get(u, key) {
                Some(Value::Bool(b)) => *b,
                Some(Value::String(s)) => !s.trim().is_empty(),
                Some(Value::Mapping(m)) => !m.is_empty(),
                Some(Value::Sequence(s)) => !s.is_empty(),
                _ => false,
            };
            if active {
                ignored.insert(key.to_owned());
            }
        }
    }
    if !ignored.is_empty() {
        ctx.notes.push(ClientImportNote::SettingsIgnored(
            ignored.into_iter().collect(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_gfc_generate_script_is_ignored_while_custom_is_detected() {
        assert!(is_default_gfc_generate_script(
            "// default\nconst onGenerate = async (config) => {\n  return config\n}\n"
        ));
        assert!(is_default_gfc_generate_script(
            "const onGenerate = async (config, metadata) => {\n  return config;\n};"
        ));
        assert!(!is_default_gfc_generate_script(
            "const onGenerate = async (config) => {\n  config.mode = 'global';\n  return config;\n}"
        ));
    }

    #[test]
    fn ms_to_unix_secs_converts_milliseconds_and_preserves_seconds() {
        assert_eq!(ms_to_unix_secs(1_800_000_000_000), 1_800_000_000);
        assert_eq!(ms_to_unix_secs(1_800_000_000), 1_800_000_000);
    }
}
