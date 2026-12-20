//! Parser for Clash for Windows (CFW), including Mihomo-patched forks.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde_yaml_ng::{Mapping, Value};
use verve_config::{DnsConfig, HotkeysConfig, ProfileSource, SyncableConfig};

use crate::error::CoreError;
use crate::subscription::MAX_SUBSCRIPTION_BODY_BYTES;

use super::common::{
    HotkeyTarget, ReadContext, SourceReader, apply_hotkey_bindings, compile_regex,
    deep_merge_mappings, extract_dns_yaml, extract_hotkey_shortcut, extract_mixed_port_checked,
    extract_sniffer_mode, extract_tun_config, get, get_bool, get_i64, get_str,
    get_string_or_number, get_u64, is_http_url, is_safe_file_name, meaningful_merge,
    normalize_delay_test, normalize_find_process_mode_opt, normalize_locale_tag,
    normalize_log_level, normalize_theme_mode, parse_bypass_list, parse_mapping, string_list,
    to_yaml,
};
use super::{
    ClientImportNote, ClientImportPlan, ClientKernelPlan, ClientNetworkPlan, ClientPreferencesPlan,
    ClientProfilePlan, ImportClient,
};

/// Mapped CFW hotkey keys in `cfw-settings.yaml`.
const CFW_HOTKEY_KEYS: [(&str, HotkeyTarget); 3] = [
    ("shortcutShowHideDashboard", HotkeyTarget::Window),
    ("shortcutSystemProxy", HotkeyTarget::SystemProxy),
    ("shortcutTun", HotkeyTarget::Tun),
];

/// Known CFW hotkey keys without a Verve action.
const CFW_UNMAPPED_HOTKEY_KEYS: [&str; 6] = [
    "shortcutMixin",
    "shortcutGlobalMode",
    "shortcutRuleMode",
    "shortcutDirectMode",
    "shortcutScriptMode",
    "shortcutRunTrayScript",
];

/// Sequence directive keys whose prepends stack at the front when combining YAML parsers.
const PREPEND_DIRECTIVE_KEYS: [&str; 3] =
    ["prepend-rules", "prepend-proxies", "prepend-proxy-groups"];

/// Sequence directive keys whose entries append in application order when combining YAML parsers.
const EXTEND_DIRECTIVE_KEYS: [&str; 6] = [
    "append-rules",
    "append-proxies",
    "append-proxy-groups",
    "delete-rules",
    "delete-proxies",
    "delete-proxy-groups",
];

pub(super) fn read_plan(
    client: ImportClient,
    ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    if client != ImportClient::ClashForWindows {
        return Err(CoreError::InvalidInput(format!(
            "unexpected client `{}` routed to cfw parser",
            client.id()
        )));
    }

    let cfw_settings = read_cfw_settings(ctx).unwrap_or_default();
    let core_config = read_core_config(ctx).unwrap_or_default();

    let mut plan = ClientImportPlan::new(client, ctx.source_path.clone());

    // Parse Mixin early so its `dns` / `tun` / `unified-delay` can act as fallbacks when absent
    // from `config.yml`.
    let mixin_map = plan_mixin(&cfw_settings, &mut plan, &mut ctx.notes);

    // Parse profiles (`profiles/list.yml` or custom `profilePath`).
    let global_user_agent = parse_global_headers(&cfw_settings, &mut ctx.notes);
    plan_profiles(ctx, &cfw_settings, global_user_agent.as_deref(), &mut plan);

    // Parse and attach `profileParsersText` onto matching remote profiles.
    if let Some(parsers_text) = get_str(&cfw_settings, "profileParsersText") {
        apply_cfw_parsers(ctx, parsers_text, &mut plan.profiles);
    }

    plan.dns = plan_dns(&core_config, mixin_map.as_ref(), ctx.current);

    let has_yaml_tun = get(&core_config, "tun")
        .and_then(Value::as_mapping)
        .is_some()
        || mixin_map
            .as_ref()
            .and_then(|m| get(m, "tun"))
            .and_then(Value::as_mapping)
            .is_some();

    if !core_config.is_empty() || !cfw_settings.is_empty() || mixin_map.is_some() {
        plan.network = Some(plan_network(
            &core_config,
            &cfw_settings,
            mixin_map.as_ref(),
            ctx.current,
            ctx.port_free,
            &mut ctx.notes,
        ));
        let preferences = plan_preferences(
            &core_config,
            &cfw_settings,
            mixin_map.as_ref(),
            ctx.current,
            &mut ctx.notes,
        );
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_cfw_keys(&cfw_settings);
        if !ignored.is_empty() {
            ctx.notes.push(ClientImportNote::SettingsIgnored(ignored));
        }
    }

    if !has_yaml_tun {
        ctx.notes.push(ClientImportNote::PartialMapping {
            detail: "Clash for Windows GUI TUN settings live in Chromium LevelDB (not YAML) \
                     and were not found in config.yml or Mixin; configure TUN in Verve if needed"
                .into(),
        });
    }

    Ok(plan)
}

// -------------------------------------------------------------------------------------------
// File resolution helpers (config.yaml / config.yml, cfw-settings.yaml, sibling fallbacks)

fn read_cfw_settings(ctx: &mut ReadContext<'_>) -> Option<Mapping> {
    if ctx.reader.exists("cfw-settings.yaml") {
        return ctx.read_yaml_mapping("cfw-settings.yaml");
    }
    if ctx.reader.exists("cfw-settings.yml") {
        return ctx.read_yaml_mapping("cfw-settings.yml");
    }
    // Check sibling `../cfw-settings.yaml` if the caller passed a nested directory.
    if !ctx.reader.is_zip()
        && let Some(parent) = ctx.source_path.parent()
    {
        for name in ["cfw-settings.yaml", "cfw-settings.yml"] {
            let candidate = parent.join(name);
            if candidate.is_file() {
                return read_external_yaml_mapping(&candidate, name, &mut ctx.notes);
            }
        }
    }
    None
}

fn read_core_config(ctx: &mut ReadContext<'_>) -> Option<Mapping> {
    if ctx.reader.exists("config.yaml") {
        return ctx.read_yaml_mapping("config.yaml");
    }
    if ctx.reader.exists("config.yml") {
        return ctx.read_yaml_mapping("config.yml");
    }
    // Check sibling `clash_win/config.yml` layout if neither `config.yaml` nor `config.yml` is in
    // `source_path`.
    if !ctx.reader.is_zip() {
        let mut candidates = vec![
            ctx.source_path.join("clash_win").join("config.yaml"),
            ctx.source_path.join("clash_win").join("config.yml"),
        ];
        if let Some(parent) = ctx.source_path.parent() {
            candidates.push(parent.join("clash_win").join("config.yaml"));
            candidates.push(parent.join("clash_win").join("config.yml"));
        }
        for candidate in candidates {
            if candidate.is_file() {
                let label = candidate
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("config.yml");
                return read_external_yaml_mapping(&candidate, label, &mut ctx.notes);
            }
        }
    }
    None
}

fn read_external_yaml_mapping(
    path: &Path,
    label: &str,
    notes: &mut Vec<ClientImportNote>,
) -> Option<Mapping> {
    let text = read_capped_local_text(path, label, notes)?;
    match parse_mapping(&text) {
        Ok(map) => Some(map),
        Err(error) => {
            notes.push(ClientImportNote::Unparsable {
                file: label.to_owned(),
                error,
            });
            None
        }
    }
}

fn read_capped_local_text(
    path: &Path,
    label: &str,
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            notes.push(ClientImportNote::UnreadableFile {
                file: label.to_owned(),
                error: err.to_string(),
            });
            return None;
        }
    };
    if !meta.is_file() {
        notes.push(ClientImportNote::UnreadableFile {
            file: label.to_owned(),
            error: "not a regular file".into(),
        });
        return None;
    }
    if meta.len() > MAX_SUBSCRIPTION_BODY_BYTES as u64 {
        notes.push(ClientImportNote::UnreadableFile {
            file: label.to_owned(),
            error: format!(
                "file is larger than {} MiB",
                MAX_SUBSCRIPTION_BODY_BYTES >> 20
            ),
        });
        return None;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            notes.push(ClientImportNote::UnreadableFile {
                file: label.to_owned(),
                error: err.to_string(),
            });
            return None;
        }
    };
    match String::from_utf8(bytes) {
        Ok(text) => Some(match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_owned(),
            None => text,
        }),
        Err(_) => {
            notes.push(ClientImportNote::UnreadableFile {
                file: label.to_owned(),
                error: "not valid UTF-8".into(),
            });
            None
        }
    }
}

// -------------------------------------------------------------------------------------------
// profiles/list.yml (or custom profilePath)

enum ProfileStore<'a> {
    Embedded {
        reader: &'a mut SourceReader,
        dir: &'static str,
    },
    Custom(SourceReader),
}

impl ProfileStore<'_> {
    fn list_files(&self) -> Vec<String> {
        match self {
            Self::Embedded { reader, dir } => reader.list_files_in_dir(dir).unwrap_or_default(),
            Self::Custom(reader) => reader.list_files_in_dir("").unwrap_or_default(),
        }
    }

    fn exists(&self, file_name: &str) -> bool {
        match self {
            Self::Embedded { reader, dir } => reader.exists(&format!("{dir}/{file_name}")),
            Self::Custom(reader) => reader.exists(file_name),
        }
    }

    fn read_text(&mut self, file_name: &str, notes: &mut Vec<ClientImportNote>) -> Option<String> {
        let rel = match self {
            Self::Embedded { dir, .. } => format!("{dir}/{file_name}"),
            Self::Custom(_) => file_name.to_owned(),
        };
        if !is_safe_file_name(file_name) {
            notes.push(ClientImportNote::UnreadableFile {
                file: rel,
                error: "unsafe file name".into(),
            });
            return None;
        }
        let res = match self {
            Self::Embedded { reader, .. } => reader.read_text(&rel),
            Self::Custom(reader) => reader.read_text(file_name),
        };
        match res {
            Ok(text) => text,
            Err(err) => {
                notes.push(ClientImportNote::UnreadableFile {
                    file: rel,
                    error: err.to_string(),
                });
                None
            }
        }
    }

    fn file_modified_unix_secs(&self, file_name: &str) -> Option<i64> {
        if !is_safe_file_name(file_name) {
            return None;
        }
        match self {
            Self::Embedded { reader, dir } => {
                reader.file_modified_unix_secs(&format!("{dir}/{file_name}"))
            }
            Self::Custom(reader) => reader.file_modified_unix_secs(file_name),
        }
    }
}

fn is_diff3_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".base.yml")
        || lower.ends_with(".change.yml")
        || lower.ends_with(".base.yaml")
        || lower.ends_with(".change.yaml")
}

fn resolve_custom_profile_dir(source_path: &Path, cfw_settings: &Mapping) -> Option<PathBuf> {
    let raw = get_str(cfw_settings, "profilePath")?;
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        source_path.join(path)
    };
    (resolved.is_dir()
        && (resolved.join("list.yml").is_file() || resolved.join("list.yaml").is_file()))
    .then_some(resolved)
}

fn plan_profiles(
    ctx: &mut ReadContext<'_>,
    cfw_settings: &Mapping,
    global_user_agent: Option<&str>,
    plan: &mut ClientImportPlan,
) {
    let custom_dir = (!ctx.reader.is_zip())
        .then(|| resolve_custom_profile_dir(&ctx.source_path, cfw_settings))
        .flatten();

    let mut existing = ctx.existing_profiles();
    let use_proxy_default =
        get_bool(cfw_settings, "updateProfileThroughClashProxy").unwrap_or(false);

    let mut store = match custom_dir {
        Some(dir) => ProfileStore::Custom(SourceReader::open_dir(dir)),
        None => ProfileStore::Embedded {
            reader: &mut ctx.reader,
            dir: "profiles",
        },
    };

    // Detect CFW diff3 (`*.base.yml` / `*.change.yml`) files and emit an explanatory note.
    let diff3_files: Vec<String> = store
        .list_files()
        .into_iter()
        .filter(|name| is_diff3_file(name))
        .collect();
    if !diff3_files.is_empty() {
        ctx.notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Ignored {} Clash for Windows diff3 file(s) (*.base.yml / *.change.yml); \
                 local diff edits already baked into cached profiles will not auto-merge on \
                 future remote refreshes in Verve",
                diff3_files.len()
            ),
        });
    }

    let list_file = if store.exists("list.yml") {
        "list.yml"
    } else if store.exists("list.yaml") {
        "list.yaml"
    } else {
        return;
    };

    let Some(list_text) = store.read_text(list_file, &mut ctx.notes) else {
        return;
    };
    let list_map = match parse_mapping(&list_text) {
        Ok(map) => map,
        Err(error) => {
            ctx.notes.push(ClientImportNote::Unparsable {
                file: format!("profiles/{list_file}"),
                error,
            });
            return;
        }
    };

    let active_index = get_i64(&list_map, "index").unwrap_or(-1);
    let Some(files) = get(&list_map, "files").and_then(Value::as_sequence) else {
        return;
    };

    let mut seen_files = HashSet::new();
    for (idx, item) in files.iter().enumerate() {
        let Some(entry) = item.as_mapping() else {
            continue;
        };
        let Some(time_file) = get_string_or_number(entry, "time") else {
            continue;
        };
        if is_diff3_file(&time_file) || !seen_files.insert(time_file.clone()) {
            continue;
        }
        let name = get_str(entry, "name").unwrap_or(&time_file).to_owned();
        let raw_url = get_str(entry, "url");

        let is_file_url = raw_url.is_some_and(|u| u.starts_with("file://"));
        let remote_url = raw_url.filter(|u| is_http_url(u)).map(str::to_owned);
        let is_unrecognized_url = raw_url.is_some() && remote_url.is_none() && !is_file_url;

        if let Some(url) = remote_url.as_deref()
            && existing.has_remote_url(url)
        {
            ctx.notes
                .push(ClientImportNote::ProfileAlreadyPresent { name });
            continue;
        }

        let yaml = store.read_text(&time_file, &mut ctx.notes);
        match (&yaml, remote_url.is_some()) {
            (None, true) => {
                ctx.notes
                    .push(ClientImportNote::RemoteProfileNeedsRefresh { name: name.clone() });
            }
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

        if is_file_url || is_unrecognized_url {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{name}` uses non-HTTP URL `{}`; imported its cached YAML as a local profile",
                    raw_url.unwrap_or_default()
                ),
            });
        }

        if let Some(cron) = get_str(entry, "cron") {
            ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Profile `{name}` uses cron schedule `{cron}` which Verve does not support; \
                     automatic update interval fell back to hourly interval if set"
                ),
            });
        }

        let per_profile_ua = get_str(entry, "headers")
            .and_then(|raw| parse_profile_headers(&name, raw, &mut ctx.notes));
        let user_agent = per_profile_ua.or_else(|| global_user_agent.map(str::to_owned));

        let interval_mins = get_u64(entry, "interval")
            .filter(|hours| *hours > 0)
            .and_then(|hours| hours.checked_mul(60))
            .and_then(|mins| u32::try_from(mins).ok());

        let source = match remote_url {
            Some(url) => ProfileSource::Remote {
                url,
                update_interval_mins: interval_mins,
                use_proxy: use_proxy_default,
                user_agent,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            None => ProfileSource::Local,
        };

        let web_page_url = get_str(entry, "homeWeb")
            .or_else(|| get_str(entry, "home"))
            .filter(|u| is_http_url(u))
            .map(str::to_owned);

        let updated_at_unix_secs = store
            .file_modified_unix_secs(&time_file)
            .or_else(|| parse_cfw_filename_timestamp_secs(&time_file))
            .filter(|t| *t > 0);

        let usage = get(entry, "subInfo")
            .and_then(Value::as_mapping)
            .map(|sub| {
                let total = get_u64(sub, "total").filter(|t| *t > 0);
                let expire = get_u64(sub, "expire")
                    .filter(|e| *e > 0)
                    .and_then(|e| i64::try_from(e).ok());
                (
                    get_u64(sub, "upload").unwrap_or(0),
                    get_u64(sub, "download").unwrap_or(0),
                    total,
                    expire,
                )
            });

        plan.profiles.push(ClientProfilePlan {
            source_id: time_file,
            name,
            source,
            yaml,
            merge_yaml: None,
            script: None,
            web_page_url,
            updated_at_unix_secs,
            usage,
            current: i64::try_from(idx).ok() == Some(active_index),
        });
    }
}

fn parse_cfw_filename_timestamp_secs(file_name: &str) -> Option<i64> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;
    let raw: u64 = stem.parse().ok()?;
    let secs = if raw >= 1_000_000_000_000 {
        raw / 1000
    } else {
        raw
    };
    i64::try_from(secs).ok()
}

fn parse_profile_headers(
    profile_name: &str,
    raw: &str,
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let mut user_agent = None;
    let mut extra_headers = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("user-agent") {
            user_agent = Some(val.to_owned());
        } else {
            extra_headers.push(key.to_owned());
        }
    }
    if !extra_headers.is_empty() {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Profile `{profile_name}` defines custom subscription header(s) [{}] that Verve \
                 does not support (only User-Agent is imported)",
                extra_headers.join(", ")
            ),
        });
    }
    user_agent
}

fn parse_global_headers(
    cfw_settings: &Mapping,
    notes: &mut Vec<ClientImportNote>,
) -> Option<String> {
    let raw = get_str(cfw_settings, "headersText")?;
    let doc = match parse_mapping(raw) {
        Ok(map) => map,
        Err(error) => {
            notes.push(ClientImportNote::Unparsable {
                file: "cfw-settings.yaml (headersText)".into(),
                error,
            });
            return None;
        }
    };
    let headers = get(&doc, "headers").and_then(Value::as_mapping)?;
    let mut user_agent = None;
    let mut extra = Vec::new();
    for (k, v) in headers {
        let Some(key) = k.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(val) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if key.eq_ignore_ascii_case("user-agent") {
            user_agent = Some(val.to_owned());
        } else {
            extra.push(key.to_owned());
        }
    }
    if !extra.is_empty() {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "Global CFW subscription header(s) [{}] are not supported by Verve \
                 (only User-Agent is imported)",
                extra.join(", ")
            ),
        });
    }
    user_agent
}

// -------------------------------------------------------------------------------------------
// Mixin (`mixinType`, `mixinText`, `mixinCode`)

/// Parses CFW Mixin settings, populating `plan.global_merge` (for YAML Mixin) or emitting
/// [`ClientImportNote::IncompatibleScript`] (for JS Mixin).
///
/// Returns the unwrapped inner `mixin:` mapping when a non-empty YAML Mixin is present.
fn plan_mixin(
    cfw_settings: &Mapping,
    plan: &mut ClientImportPlan,
    notes: &mut Vec<ClientImportNote>,
) -> Option<Mapping> {
    let mixin_type = get_u64(cfw_settings, "mixinType").unwrap_or(0);
    let mixin_code = get_str(cfw_settings, "mixinCode");

    if mixin_type == 1 {
        if mixin_code.is_some() {
            notes.push(ClientImportNote::IncompatibleScript {
                name: "Global Mixin (JavaScript)".into(),
                reason: "Clash for Windows JavaScript Mixin uses CommonJS `module.exports.parse` \
                         with Node helpers (`yaml`, `axios`, `notify`) and cannot run verbatim \
                         in Verve's QuickJS `function main(config)` sandbox"
                    .into(),
            });
        }
        return None;
    }

    if let Some(code) = mixin_code
        && !is_default_cfw_js_mixin(code)
    {
        notes.push(ClientImportNote::IncompatibleScript {
            name: "Global Mixin (JavaScript)".into(),
            reason: "Clash for Windows JavaScript Mixin uses CommonJS `module.exports.parse` \
                     and cannot run verbatim in Verve's QuickJS `function main(config)` sandbox"
                .into(),
        });
    }

    let raw_yaml = get_str(cfw_settings, "mixinText")?;
    let parsed = match parse_mapping(raw_yaml) {
        Ok(map) => map,
        Err(error) => {
            notes.push(ClientImportNote::Unparsable {
                file: "cfw-settings.yaml (mixinText)".into(),
                error,
            });
            return None;
        }
    };
    let inner = get(&parsed, "mixin").and_then(Value::as_mapping)?.clone();
    if inner.is_empty() {
        return None;
    }

    plan.global_merge = meaningful_merge(&to_yaml(&inner));
    if plan.global_merge.is_some() {
        notes.push(ClientImportNote::PartialMapping {
            detail: "Clash for Windows YAML Mixin performs shallow top-level replacement whereas \
                     Verve Global Merge deep-merges nested mappings (and CFW's GUI Mixin switch \
                     is stored in Chromium LevelDB); Global Merge was imported disabled so you can \
                     review and enable it safely"
                .into(),
        });
    }
    Some(inner)
}

fn is_default_cfw_js_mixin(code: &str) -> bool {
    let stripped: String = code
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    stripped.is_empty()
        || stripped
            == "module.exports.parse=({content,name,url},{yaml,axios,notify})=>{returncontent}"
        || stripped
            == "module.exports.parse=({content,name,url},{yaml,axios,notify})=>{returncontent;}"
        || stripped
            == "module.exports.parse=async({content,name,url},{yaml,axios,notify})=>{returncontent}"
        || stripped
            == "module.exports.parse=async({content,name,url},{yaml,axios,notify})=>{returncontent;}"
}

// -------------------------------------------------------------------------------------------
// Parsers (`profileParsersText`)

fn apply_cfw_parsers(
    ctx: &mut ReadContext<'_>,
    parsers_text: &str,
    profiles: &mut [ClientProfilePlan],
) {
    let doc = match parse_mapping(parsers_text) {
        Ok(map) => map,
        Err(error) => {
            ctx.notes.push(ClientImportNote::Unparsable {
                file: "cfw-settings.yaml (profileParsersText)".into(),
                error,
            });
            return;
        }
    };
    let Some(parsers) = get(&doc, "parsers").and_then(Value::as_sequence) else {
        return;
    };

    let mut per_profile_merges: Vec<Vec<Mapping>> = vec![Vec::new(); profiles.len()];

    for (entry_idx, item) in parsers.iter().enumerate() {
        let Some(entry) = item.as_mapping() else {
            continue;
        };
        let exact_url = get_str(entry, "url");
        let reg_pattern = get_str(entry, "reg");
        if exact_url.is_none() && reg_pattern.is_none() {
            continue;
        }

        let compiled_reg = match reg_pattern {
            Some(pattern) => match compile_regex(pattern) {
                Ok(re) => Some(re),
                Err(err) => {
                    ctx.notes.push(ClientImportNote::Unparsable {
                        file: format!("cfw-settings.yaml (parsers[{entry_idx}].reg)"),
                        error: err.to_string(),
                    });
                    continue;
                }
            },
            None => None,
        };

        let matched_indices: Vec<usize> = profiles
            .iter()
            .enumerate()
            .filter_map(|(idx, profile)| {
                let ProfileSource::Remote { url, .. } = &profile.source else {
                    return None;
                };
                let url_hit = exact_url.is_some_and(|target| url.trim() == target);
                let reg_hit = compiled_reg.as_ref().is_some_and(|re| re.is_match(url));
                (url_hit || reg_hit).then_some(idx)
            })
            .collect();

        let parser_label = if !matched_indices.is_empty() {
            matched_indices
                .iter()
                .map(|&i| profiles[i].name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            exact_url.or(reg_pattern).unwrap_or("CFW Parser").to_owned()
        };

        // 1. Inline `code:` JS parser -> incompatible
        if get_str(entry, "code").is_some() {
            ctx.notes.push(ClientImportNote::IncompatibleScript {
                name: format!("Parser ({parser_label})"),
                reason: "Clash for Windows JavaScript parsers receive raw YAML text via CommonJS \
                         `module.exports.parse(raw, ...)` and cannot run in Verve's QuickJS \
                         `function main(config)` sandbox"
                    .into(),
            });
        }

        // 2. `remote:` JS parser -> incompatible
        if get(entry, "remote").is_some() {
            ctx.notes.push(ClientImportNote::IncompatibleScript {
                name: format!("Remote Parser ({parser_label})"),
                reason: "Clash for Windows remote JavaScript parsers are incompatible with \
                         Verve's offline QuickJS `function main(config)` sandbox"
                    .into(),
            });
        }

        // 3. `file:` local parser (`.js` -> incompatible; `.yml`/`.yaml` -> YAML parser)
        let mut yaml_blocks: Vec<Mapping> = Vec::new();
        if let Some(file_path) = get_str(entry, "file") {
            let lower = file_path.to_ascii_lowercase();
            if lower.ends_with(".js") {
                ctx.notes.push(ClientImportNote::IncompatibleScript {
                    name: format!("File Parser `{file_path}` ({parser_label})"),
                    reason: "Clash for Windows `.js` parsers use CommonJS `module.exports.parse` \
                             on raw YAML text and cannot run in Verve's QuickJS sandbox"
                        .into(),
                });
            } else if (lower.ends_with(".yml") || lower.ends_with(".yaml"))
                && let Some(file_map) = read_cfw_parser_yaml_file(ctx, file_path)
            {
                let converted = convert_cfw_yaml_parser(&parser_label, &file_map, &mut ctx.notes);
                if !converted.is_empty() {
                    yaml_blocks.push(converted);
                }
            }
        }

        // 4. Inline `yaml:` parser
        if let Some(yaml_map) = get(entry, "yaml").and_then(Value::as_mapping) {
            let converted = convert_cfw_yaml_parser(&parser_label, yaml_map, &mut ctx.notes);
            if !converted.is_empty() {
                yaml_blocks.push(converted);
            }
        }

        if !yaml_blocks.is_empty() {
            for &profile_idx in &matched_indices {
                per_profile_merges[profile_idx].extend(yaml_blocks.iter().cloned());
            }
        }
    }

    for (profile_idx, blocks) in per_profile_merges.into_iter().enumerate() {
        if blocks.is_empty() {
            continue;
        }
        let target = profiles[profile_idx].name.clone();
        profiles[profile_idx].merge_yaml = combine_parser_merges(&target, blocks, &mut ctx.notes);
    }
}

fn read_cfw_parser_yaml_file(ctx: &mut ReadContext<'_>, raw_path: &str) -> Option<Mapping> {
    let path = Path::new(raw_path);
    if !path.is_absolute() && ctx.reader.exists(raw_path) {
        return ctx.read_yaml_mapping(raw_path);
    }
    if !ctx.reader.is_zip() {
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            ctx.source_path.join(path)
        };
        if resolved.is_file() {
            return read_external_yaml_mapping(&resolved, raw_path, &mut ctx.notes);
        }
    }
    ctx.notes.push(ClientImportNote::UnreadableFile {
        file: raw_path.to_owned(),
        error: "CFW YAML parser file not found".into(),
    });
    None
}

/// Converts a single CFW YAML parser object into a Verve Merge YAML mapping.
fn convert_cfw_yaml_parser(
    label: &str,
    yaml_map: &Mapping,
    notes: &mut Vec<ClientImportNote>,
) -> Mapping {
    let mut out = Mapping::new();

    for key in PREPEND_DIRECTIVE_KEYS
        .into_iter()
        .chain(EXTEND_DIRECTIVE_KEYS)
    {
        if let Some(val) = get(yaml_map, key)
            && !val.as_sequence().is_some_and(Vec::is_empty)
        {
            out.insert(Value::from(key), val.clone());
        }
    }

    if let Some(providers) = get(yaml_map, "mix-proxy-providers").and_then(Value::as_mapping)
        && !providers.is_empty()
    {
        insert_or_merge(
            &mut out,
            Value::from("proxy-providers"),
            Value::Mapping(providers.clone()),
        );
    }
    if let Some(providers) = get(yaml_map, "mix-rule-providers").and_then(Value::as_mapping)
        && !providers.is_empty()
    {
        insert_or_merge(
            &mut out,
            Value::from("rule-providers"),
            Value::Mapping(providers.clone()),
        );
    }
    if let Some(mix_obj) = get(yaml_map, "mix-object").and_then(Value::as_mapping) {
        for (k, v) in mix_obj {
            insert_or_merge(&mut out, k.clone(), v.clone());
        }
    }

    if get(yaml_map, "commands")
        .and_then(Value::as_sequence)
        .is_some_and(|s| !s.is_empty())
    {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "CFW YAML parser for `{label}` uses `commands` mutation rules which have no \
                 equivalent in Verve Merge YAML and were skipped"
            ),
        });
    }
    if get(yaml_map, "key-orders")
        .and_then(Value::as_sequence)
        .is_some_and(|s| !s.is_empty())
    {
        notes.push(ClientImportNote::PartialMapping {
            detail: format!(
                "CFW YAML parser for `{label}` uses `key-orders` which has no equivalent in \
                 Verve Merge YAML and was skipped"
            ),
        });
    }

    out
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

fn combine_parser_merges(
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

// -------------------------------------------------------------------------------------------
// config.yaml / config.yml + cfw-settings.yaml -> DNS, Network, Preferences, Ignored

fn plan_dns(
    core_config: &Mapping,
    mixin_map: Option<&Mapping>,
    current: &SyncableConfig,
) -> Option<DnsConfig> {
    let (dns_map, hosts_map) = if let Some(dns) =
        get(core_config, "dns").and_then(Value::as_mapping)
        && !dns.is_empty()
    {
        let hosts = get(core_config, "hosts")
            .and_then(Value::as_mapping)
            .filter(|h| !h.is_empty());
        (dns, hosts)
    } else if let Some(mixin) = mixin_map
        && let Some(dns) = get(mixin, "dns").and_then(Value::as_mapping)
        && !dns.is_empty()
    {
        let hosts = get(mixin, "hosts")
            .and_then(Value::as_mapping)
            .filter(|h| !h.is_empty());
        (dns, hosts)
    } else {
        return None;
    };

    let enabled = get_bool(dns_map, "enable").unwrap_or(true);
    Some(extract_dns_yaml(dns_map, hosts_map, enabled, &current.dns))
}

fn plan_network(
    core_config: &Mapping,
    cfw_settings: &Mapping,
    mixin_map: Option<&Mapping>,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<ClientImportNote>,
) -> ClientNetworkPlan {
    let candidate_port = get_u64(core_config, "mixed-port")
        .filter(|p| *p > 0)
        .or_else(|| get_u64(core_config, "port").filter(|p| *p > 0))
        .or_else(|| get_u64(core_config, "socks-port").filter(|p| *p > 0))
        .and_then(|port| u16::try_from(port).ok());
    let mixed_port =
        extract_mixed_port_checked(candidate_port, current.mixed_port, port_free, notes);

    let system_proxy_bypass = parse_cfw_bypass(cfw_settings, notes)
        .unwrap_or_else(|| current.system_proxy_bypass.clone());

    let tun_map = get(core_config, "tun")
        .and_then(Value::as_mapping)
        .or_else(|| {
            mixin_map
                .and_then(|m| get(m, "tun"))
                .and_then(Value::as_mapping)
        });

    if tun_map.and_then(|t| get_bool(t, "enable")) == Some(true) {
        notes.push(ClientImportNote::SwitchesSkipped);
    }

    let tun = tun_map.map_or_else(
        || current.tun.clone(),
        |map| extract_tun_config(map, &current.tun, notes),
    );

    ClientNetworkPlan {
        mixed_port,
        allow_lan: get_bool(core_config, "allow-lan").unwrap_or(current.allow_lan),
        ipv6: get_bool(core_config, "ipv6").unwrap_or(current.ipv6),
        system_proxy_bypass,
        use_default_bypass: current.use_default_bypass,
        sysproxy_guard_enabled: current.sysproxy_guard_enabled,
        sysproxy_guard_interval_secs: current.sysproxy_guard_interval_secs,
        tun,
    }
}

fn parse_cfw_bypass(
    cfw_settings: &Mapping,
    notes: &mut Vec<ClientImportNote>,
) -> Option<Vec<String>> {
    if let Some(raw) = get_str(cfw_settings, "bypassText") {
        match parse_mapping(raw) {
            Ok(doc) => {
                if let Some(list) = get(&doc, "bypass").and_then(string_list) {
                    return Some(list);
                }
            }
            Err(error) => {
                notes.push(ClientImportNote::Unparsable {
                    file: "cfw-settings.yaml (bypassText)".into(),
                    error,
                });
            }
        }
    }
    if let Some(val) = get(cfw_settings, "bypass") {
        return string_list(val).or_else(|| val.as_str().map(parse_bypass_list));
    }
    None
}

fn plan_preferences(
    core_config: &Mapping,
    cfw_settings: &Mapping,
    mixin_map: Option<&Mapping>,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> ClientPreferencesPlan {
    let mut prefs = ClientPreferencesPlan::default();

    // Theme: `systemTheme: true` -> `"system"`, else `theme`: 0 = Light, 1 = Dark, 2/3 = custom.
    if get_bool(cfw_settings, "systemTheme") == Some(true) {
        prefs.theme_mode = Some("system".into());
    } else if let Some(theme_val) = get(cfw_settings, "theme") {
        if let Some(idx) = theme_val.as_u64() {
            match idx {
                0 => prefs.theme_mode = Some("light".into()),
                1 => prefs.theme_mode = Some("dark".into()),
                other => notes.push(ClientImportNote::PartialMapping {
                    detail: format!(
                        "Clash for Windows custom theme index `{other}` has no Verve equivalent; \
                         theme mode was left unchanged"
                    ),
                }),
            }
        } else if let Some(s) = theme_val.as_str() {
            prefs.theme_mode = normalize_theme_mode(s);
        }
    }

    // Language: integer index `0` = zh-CN, `1` = en-US (or string tag fallback).
    if let Some(lang_val) = get(cfw_settings, "language") {
        if let Some(idx) = lang_val.as_u64() {
            match idx {
                0 => prefs.locale = Some("zh-CN".into()),
                1 => prefs.locale = Some("en-US".into()),
                other => notes.push(ClientImportNote::UnknownLanguage(other.to_string())),
            }
        } else if let Some(s) = lang_val.as_str() {
            prefs.locale = normalize_locale_tag(s, notes);
        }
    }

    prefs.hotkeys = plan_hotkeys(cfw_settings, current, notes);

    let log_level = get_str(core_config, "log-level")
        .or_else(|| mixin_map.and_then(|m| get_str(m, "log-level")))
        .and_then(normalize_log_level);
    let unified_delay = get_bool(core_config, "unified-delay")
        .or_else(|| mixin_map.and_then(|m| get_bool(m, "unified-delay")));
    let tcp_concurrent = get_bool(core_config, "tcp-concurrent")
        .or_else(|| mixin_map.and_then(|m| get_bool(m, "tcp-concurrent")));
    let (test_url, timeout) = normalize_delay_test(
        get_str(cfw_settings, "latencyUrl"),
        get_u64(cfw_settings, "latencyTimeout"),
    );

    let sniffer_mode =
        extract_sniffer_mode(core_config).or_else(|| mixin_map.and_then(extract_sniffer_mode));
    let find_process_mode = get_str(core_config, "find-process-mode")
        .or_else(|| mixin_map.and_then(|m| get_str(m, "find-process-mode")))
        .and_then(normalize_find_process_mode_opt);

    if log_level.is_some()
        || unified_delay.is_some()
        || tcp_concurrent.is_some()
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
            default_delay_test_timeout_ms: timeout.unwrap_or(current.default_delay_test_timeout_ms),
            tcp_concurrent,
            sniffer_mode,
            find_process_mode: find_process_mode.map(str::to_owned),
        });
    }

    prefs
}

fn plan_hotkeys(
    cfw_settings: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<ClientImportNote>,
) -> Option<HotkeysConfig> {
    let mut used = HashSet::new();
    let mut bindings = Vec::new();

    for (key, target) in CFW_HOTKEY_KEYS {
        let Some(raw) = get_str(cfw_settings, key) else {
            continue;
        };
        let Some(canonical) = extract_hotkey_shortcut(raw).filter(|k| !used.contains(k)) else {
            notes.push(ClientImportNote::UnmappedHotkey(format!("{key},{raw}")));
            continue;
        };
        used.insert(canonical.clone());
        bindings.push((target, canonical));
    }

    for key in CFW_UNMAPPED_HOTKEY_KEYS {
        if let Some(raw) = get_str(cfw_settings, key) {
            notes.push(ClientImportNote::UnmappedHotkey(format!("{key},{raw}")));
        }
    }

    if bindings.is_empty() {
        return None;
    }
    apply_hotkey_bindings(Some(true), bindings, current)
}

fn ignored_cfw_keys(cfw_settings: &Mapping) -> Vec<String> {
    let mut ignored = BTreeSet::new();
    let pac_active = get_u64(cfw_settings, "systemProxyTypeIndex") == Some(1)
        || get_u64(cfw_settings, "systemProxyType") == Some(1)
        || get_str(cfw_settings, "systemProxyType").is_some_and(|s| s.eq_ignore_ascii_case("pac"));

    if pac_active {
        ignored.insert("systemProxyType (PAC)".to_owned());
        if get_str(cfw_settings, "pacContentText").is_some() {
            ignored.insert("pacContentText".to_owned());
        }
    }
    for key in ["randomMixedPort", "randomControllerPort"] {
        if get_bool(cfw_settings, key) == Some(true) {
            ignored.insert(key.to_owned());
        }
    }
    if get_str(cfw_settings, "staticSystemProxyHost").is_some() {
        ignored.insert("staticSystemProxyHost".to_owned());
    }
    ignored.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cfw_js_mixin_template_is_detected() {
        let default_code = "// Mixin\nmodule.exports.parse = ({ content, name, url }, { yaml, axios, notify }) => {\n  return content\n}\n";
        assert!(is_default_cfw_js_mixin(default_code));

        let custom_code = "module.exports.parse = ({ content }, { yaml }) => { content.mode = 'rule'; return content; }";
        assert!(!is_default_cfw_js_mixin(custom_code));
    }

    #[test]
    fn filename_timestamp_fallback_parses_epoch_ms_and_secs() {
        assert_eq!(
            parse_cfw_filename_timestamp_secs("1700000000000.yml"),
            Some(1_700_000_000)
        );
        assert_eq!(
            parse_cfw_filename_timestamp_secs("1700000000.yml"),
            Some(1_700_000_000)
        );
        assert_eq!(parse_cfw_filename_timestamp_secs("custom.yml"), None);
    }

    #[test]
    fn diff3_file_detection_matches_base_and_change_files() {
        assert!(is_diff3_file("1700000000000.yml.base.yml"));
        assert!(is_diff3_file("1700000000000.change.yml"));
        assert!(!is_diff3_file("1700000000000.yml"));
        assert!(!is_diff3_file("list.yml"));
    }
}
