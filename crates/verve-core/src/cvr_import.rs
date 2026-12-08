//! Read-only import plan built from a Clash Verge Rev (CVR) data directory.
//!
//! [`read_cvr_import_plan`] only reads CVR's files and never writes to CVR's directory. The
//! coordinator applies a plan part by part through the regular Verve handlers after taking a
//! backup of Verve's own data (see [`crate::MaintenanceCommand::ApplyCvrImport`]).
//!
//! Mapped CVR files:
//!
//! - `profiles.yaml` + `profiles/*`: remote and local profiles, each profile's Merge and Script,
//!   its Rules / Proxies / Groups sequence enhancements (converted into Merge
//!   `prepend-*` / `append-*` keys), and the global `Merge` / `Script` items;
//! - `dns_config.yaml` (+ `enable_dns_settings` in `verge.yaml`): DNS override in raw YAML mode;
//! - `verge.yaml` + `config.yaml`: mixed port, LAN/IPv6, system proxy bypass & guard, TUN
//!   parameters, theme, language, accent color, hotkeys, and latency test defaults.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};
use verve_config::{
    DnsConfig, HotkeysConfig, MAX_DELAY_TEST_TIMEOUT_MS, MAX_SYSPROXY_GUARD_INTERVAL_SECS,
    MIN_DELAY_TEST_TIMEOUT_MS, MIN_SYSPROXY_GUARD_INTERVAL_SECS, ProfileEntry, ProfileSource,
    SyncableConfig, TunConfig, normalize_hotkey_shortcut,
};

use crate::error::CoreError;
use crate::subscription::MAX_SUBSCRIPTION_BODY_BYTES;

/// Name of CVR's data directory (its Tauri bundle identifier).
pub const CVR_DATA_DIR_NAME: &str = "io.github.clash-verge-rev.clash-verge-rev";

/// UID of CVR's global Merge item (`profiles/Merge.yaml`).
const CVR_GLOBAL_MERGE_UID: &str = "Merge";
/// UID of CVR's global Script item (`profiles/Script.js`).
const CVR_GLOBAL_SCRIPT_UID: &str = "Script";

/// Placeholder profile written for a remote profile whose CVR file is missing; it is refreshed
/// from its URL right after the import.
pub const MISSING_REMOTE_PLACEHOLDER_YAML: &str = "proxies: []\nproxy-groups: []\nrules: []\n";

/// CVR's hotkey function names mapped to Verve hotkey actions.
const HOTKEY_ACTIONS: [(&str, HotkeyTarget); 3] = [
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

#[derive(Clone, Copy)]
enum HotkeyTarget {
    Window,
    SystemProxy,
    Tun,
}

/// Default location of CVR's data directory for the current user, if it can be resolved
/// (`%APPDATA%\io.github.clash-verge-rev.clash-verge-rev` on Windows).
///
/// CVR stores its data in Tauri's `app_data_dir()`, which is the roaming application data
/// directory on Windows, `~/Library/Application Support` on macOS, and `$XDG_DATA_HOME` (or
/// `~/.local/share`) on Linux.
pub fn default_cvr_data_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        })
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    }?;
    Some(base.join(CVR_DATA_DIR_NAME))
}

/// Returns `true` when `dir` holds CVR's settings (`verge.yaml`) or profile index
/// (`profiles.yaml`).
pub fn looks_like_cvr_dir(dir: &Path) -> bool {
    dir.join("verge.yaml").is_file() || dir.join("profiles.yaml").is_file()
}

/// Independently applied parts of a CVR import; a failing part never blocks the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CvrImportPart {
    /// Remote and local profiles with their per-profile Merge / Script.
    Profiles,
    /// Global Merge YAML and global Script.
    GlobalOverrides,
    /// DNS override from `dns_config.yaml`.
    Dns,
    /// Mixed port, LAN/IPv6, system proxy bypass & guard, and TUN parameters.
    Network,
    /// Theme, language, accent color, hotkeys, log level, and latency test defaults.
    Preferences,
}

impl CvrImportPart {
    /// Every part in apply order.
    pub const ALL: [Self; 5] = [
        Self::Profiles,
        Self::GlobalOverrides,
        Self::Dns,
        Self::Network,
        Self::Preferences,
    ];
}

/// Something the user should know about an import plan or its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CvrImportNote {
    /// A CVR file could not be read; the part that depends on it is skipped.
    UnreadableFile {
        /// File name relative to the CVR directory.
        file: String,
        /// Read error.
        error: String,
    },
    /// A CVR file is not valid YAML of the expected shape; it is skipped.
    Unparsable {
        /// File name relative to the CVR directory.
        file: String,
        /// Parse error.
        error: String,
    },
    /// A local profile has no readable file and is not imported.
    LocalProfileSkipped {
        /// Profile name.
        name: String,
    },
    /// A remote profile has no readable file; it is imported and refreshed from its URL.
    RemoteProfileNeedsRefresh {
        /// Profile name.
        name: String,
    },
    /// A profile with the same subscription URL (or identical local content) already exists.
    ProfileAlreadyPresent {
        /// Profile name.
        name: String,
    },
    /// The profile's Rules / Proxies / Groups enhancements were converted into its Merge
    /// `prepend-*` / `append-*` / `delete-*` keys.
    SequencesConverted {
        /// Profile name.
        name: String,
    },
    /// CVR's mixed port is in use by another program; Verve keeps its current port.
    PortKept {
        /// CVR's port.
        port: u16,
        /// Port Verve keeps.
        kept: u16,
    },
    /// System proxy, TUN, and auto-launch switches are not imported; turn them on in Verve.
    SwitchesSkipped,
    /// CVR's UI language has no Verve translation.
    UnknownLanguage(String),
    /// A CVR hotkey has no Verve action or an unrecognized key combination.
    UnmappedHotkey(String),
    /// Unsupported CVR settings that are not imported (WebDAV, PAC, tray, lightweight mode, ...).
    SettingsIgnored(Vec<String>),
    /// Activating CVR's current profile failed after import.
    ActivateFailed(String),
}

/// One CVR profile to import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrProfilePlan {
    /// CVR item UID.
    pub cvr_uid: String,
    /// Display name.
    pub name: String,
    /// Remote subscription settings or local origin.
    pub source: ProfileSource,
    /// Profile YAML; `None` for a remote profile whose file is missing (refreshed after import).
    pub yaml: Option<String>,
    /// Per-profile Merge YAML (including converted sequence enhancements).
    pub merge_yaml: Option<String>,
    /// Per-profile JS Script.
    pub script: Option<String>,
    /// Provider homepage (`home`).
    pub web_page_url: Option<String>,
    /// Last update time recorded by CVR (Unix seconds).
    pub updated_at_unix_secs: Option<i64>,
    /// Usage recorded by CVR: `(upload, download, total, expire)`.
    pub usage: Option<(u64, u64, Option<u64>, Option<i64>)>,
    /// Whether this is CVR's current profile.
    pub current: bool,
}

/// Network settings to apply (complete values, starting from Verve's current settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrNetworkPlan {
    /// Mixed port (kept at Verve's value when CVR's port is in use).
    pub mixed_port: u16,
    /// `allow-lan`.
    pub allow_lan: bool,
    /// `ipv6`.
    pub ipv6: bool,
    /// Custom system proxy bypass entries.
    pub system_proxy_bypass: Vec<String>,
    /// Whether the OS default bypass list is merged in.
    pub use_default_bypass: bool,
    /// System proxy guard.
    pub sysproxy_guard_enabled: bool,
    /// System proxy guard interval in seconds.
    pub sysproxy_guard_interval_secs: u64,
    /// TUN parameters (the TUN switch itself is not imported).
    pub tun: TunConfig,
}

/// Kernel behaviour defaults to apply (complete values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrKernelPlan {
    /// Kernel log level.
    pub log_level: String,
    /// `unified-delay`.
    pub unified_delay: bool,
    /// Close connections when switching nodes.
    pub auto_close_connections: bool,
    /// Latency test URL.
    pub default_delay_test_url: String,
    /// Latency test timeout in milliseconds.
    pub default_delay_test_timeout_ms: u64,
}

/// Appearance, hotkey, and kernel defaults to apply; `None` fields are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrPreferencesPlan {
    /// `system`, `light`, or `dark`.
    pub theme_mode: Option<String>,
    /// `zh-CN` or `en-US`.
    pub locale: Option<String>,
    /// Accent color as ARGB.
    pub theme_seed_color: Option<u32>,
    /// Global hotkeys.
    pub hotkeys: Option<HotkeysConfig>,
    /// Kernel behaviour defaults.
    pub kernel: Option<CvrKernelPlan>,
}

impl CvrPreferencesPlan {
    fn is_empty(&self) -> bool {
        self.theme_mode.is_none()
            && self.locale.is_none()
            && self.theme_seed_color.is_none()
            && self.hotkeys.is_none()
            && self.kernel.is_none()
    }
}

/// Read-only import plan computed from a CVR data directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrImportPlan {
    /// CVR data directory the plan was read from.
    pub source_dir: PathBuf,
    /// Profiles to import, in CVR order.
    pub profiles: Vec<CvrProfilePlan>,
    /// Global Merge YAML.
    pub global_merge: Option<String>,
    /// Global Script.
    pub global_script: Option<String>,
    /// DNS override.
    pub dns: Option<DnsConfig>,
    /// Network settings.
    pub network: Option<CvrNetworkPlan>,
    /// Appearance, hotkeys, and kernel defaults.
    pub preferences: Option<CvrPreferencesPlan>,
    /// Notes found while reading and planning.
    pub notes: Vec<CvrImportNote>,
}

impl CvrImportPlan {
    /// Parts this plan has something to import for, in apply order.
    pub fn available_parts(&self) -> Vec<CvrImportPart> {
        CvrImportPart::ALL
            .into_iter()
            .filter(|part| self.has_part(*part))
            .collect()
    }

    /// Whether this plan has something to import for `part`.
    pub fn has_part(&self, part: CvrImportPart) -> bool {
        match part {
            CvrImportPart::Profiles => !self.profiles.is_empty(),
            CvrImportPart::GlobalOverrides => {
                self.global_merge.is_some() || self.global_script.is_some()
            }
            CvrImportPart::Dns => self.dns.is_some(),
            CvrImportPart::Network => self.network.is_some(),
            CvrImportPart::Preferences => self.preferences.is_some(),
        }
    }
}

/// Outcome of applying a [`CvrImportPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CvrImportReport {
    /// Directory holding the backup of Verve's data taken before anything was changed.
    pub backup_dir: PathBuf,
    /// Parts applied successfully.
    pub applied: Vec<CvrImportPart>,
    /// Parts that failed with their error; Verve's data for these parts is unchanged.
    pub failed: Vec<(CvrImportPart, String)>,
    /// Names of imported profiles.
    pub imported_profiles: Vec<String>,
    /// IDs of imported remote profiles being refreshed from their URL.
    pub refreshing_profile_ids: Vec<String>,
    /// Plan notes plus notes produced while applying.
    pub notes: Vec<CvrImportNote>,
}

/// Reads CVR's data directory and computes an import plan against Verve's `current` settings.
///
/// - `port_free(port)` reports whether a port can be used (free, or already Verve's own);
/// - `existing_profile_yaml(entry)` returns the YAML of an existing Verve local profile so
///   identical local profiles are not imported twice.
///
/// A single unreadable or malformed file only adds a note; the call fails only when `dir` does
/// not look like a CVR data directory.
pub fn read_cvr_import_plan(
    dir: &Path,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    existing_profile_yaml: &dyn Fn(&ProfileEntry) -> Option<String>,
) -> Result<CvrImportPlan, CoreError> {
    if !looks_like_cvr_dir(dir) {
        return Err(CoreError::InvalidInput(format!(
            "`{}` is not a Clash Verge Rev data directory (no verge.yaml or profiles.yaml)",
            dir.display()
        )));
    }
    let mut reader = Reader {
        dir,
        notes: Vec::new(),
    };
    let verge = reader.mapping("verge.yaml").unwrap_or_default();
    let config = reader.mapping("config.yaml").unwrap_or_default();
    let dns_text = reader.text("dns_config.yaml");
    let profiles_index = reader.mapping("profiles.yaml");

    let mut plan = CvrImportPlan {
        source_dir: dir.to_path_buf(),
        ..CvrImportPlan::default()
    };
    if let Some(index) = profiles_index {
        plan_profiles(
            &mut reader,
            &index,
            current,
            existing_profile_yaml,
            &mut plan,
        );
    }
    plan.dns = dns_text.and_then(|text| plan_dns(&text, &verge, current, &mut reader.notes));
    if !verge.is_empty() || !config.is_empty() {
        plan.network = Some(plan_network(
            &verge,
            &config,
            current,
            port_free,
            &mut reader.notes,
        ));
        let preferences = plan_preferences(&verge, &config, current, &mut reader.notes);
        plan.preferences = (!preferences.is_empty()).then_some(preferences);
        let ignored = ignored_verge_keys(&verge);
        if !ignored.is_empty() {
            reader.notes.push(CvrImportNote::SettingsIgnored(ignored));
        }
    }
    plan.notes = reader.notes;
    Ok(plan)
}

struct Reader<'a> {
    dir: &'a Path,
    notes: Vec<CvrImportNote>,
}

impl Reader<'_> {
    /// Reads `file` (relative to the CVR directory); a missing file yields `None` silently.
    fn text(&mut self, file: &str) -> Option<String> {
        match read_text(&self.dir.join(file)) {
            Ok(text) => text,
            Err(err) => {
                self.notes.push(CvrImportNote::UnreadableFile {
                    file: file.to_owned(),
                    error: err.to_string(),
                });
                None
            }
        }
    }

    fn mapping(&mut self, file: &str) -> Option<Mapping> {
        let text = self.text(file)?;
        match parse_mapping(&text) {
            Ok(map) => Some(map),
            Err(error) => {
                self.notes.push(CvrImportNote::Unparsable {
                    file: file.to_owned(),
                    error,
                });
                None
            }
        }
    }

    /// Reads a profile/enhancement file from `profiles/`, refusing unsafe file names.
    fn profile_file(&mut self, file: &str) -> Option<String> {
        if !is_safe_file_name(file) {
            self.notes.push(CvrImportNote::UnreadableFile {
                file: format!("profiles/{file}"),
                error: "unsafe file name".into(),
            });
            return None;
        }
        self.text(&format!("profiles/{file}"))
    }
}

/// Reads a UTF-8 text file (BOM stripped); `Ok(None)` when it does not exist.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if meta.len() > MAX_SUBSCRIPTION_BODY_BYTES as u64 {
        return Err(io::Error::other(format!(
            "file is larger than {} MiB",
            MAX_SUBSCRIPTION_BODY_BYTES >> 20
        )));
    }
    let text = String::from_utf8(std::fs::read(path)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not valid UTF-8"))?;
    Ok(Some(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => text,
    }))
}

/// Parses a YAML mapping; an empty or `null` document is an empty mapping.
fn parse_mapping(text: &str) -> Result<Mapping, String> {
    match serde_yaml_ng::from_str::<Value>(text) {
        Ok(Value::Mapping(map)) => Ok(map),
        Ok(Value::Null) => Ok(Mapping::new()),
        Ok(_) => Err("expected a YAML mapping".into()),
        Err(err) => Err(err.to_string()),
    }
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.contains("..")
}

fn get<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| !value.is_null())
}

fn get_str<'a>(map: &'a Mapping, key: &str) -> Option<&'a str> {
    get(map, key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn get_bool(map: &Mapping, key: &str) -> Option<bool> {
    get(map, key)?.as_bool()
}

fn get_u64(map: &Mapping, key: &str) -> Option<u64> {
    let value = get(map, key)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    Some(
        value
            .as_sequence()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

fn to_yaml(map: &Mapping) -> String {
    serde_yaml_ng::to_string(map).unwrap_or_default()
}

// -------------------------------------------------------------------------------------------
// profiles.yaml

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

fn parse_items(index: &Mapping) -> Vec<CvrItem> {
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

fn plan_profiles(
    reader: &mut Reader<'_>,
    index: &Mapping,
    current: &SyncableConfig,
    existing_profile_yaml: &dyn Fn(&ProfileEntry) -> Option<String>,
    plan: &mut CvrImportPlan,
) {
    let items = parse_items(index);
    let current_uid = get_str(index, "current");
    let by_uid: BTreeMap<&str, &CvrItem> =
        items.iter().map(|item| (item.uid.as_str(), item)).collect();

    // Global Merge / Script: always applied by CVR.
    if let Some(item) = by_uid.get(CVR_GLOBAL_MERGE_UID)
        && let Some(text) = reader.profile_file(&item.file)
    {
        plan.global_merge = meaningful_merge(&text);
    }
    if let Some(item) = by_uid.get(CVR_GLOBAL_SCRIPT_UID)
        && let Some(text) = reader.profile_file(&item.file)
    {
        plan.global_script = meaningful_script(&text);
    }

    let existing_urls: HashSet<&str> = current
        .profiles
        .iter()
        .filter_map(|entry| match &entry.source {
            ProfileSource::Remote { url, .. } => Some(url.trim()),
            ProfileSource::Local => None,
        })
        .collect();
    let mut local_contents: Option<Vec<String>> = None;

    for item in items
        .iter()
        .filter(|item| matches!(item.kind.as_str(), "remote" | "local"))
    {
        let remote_url = (item.kind == "remote")
            .then(|| item.url.clone())
            .flatten()
            .filter(|url| url.starts_with("http://") || url.starts_with("https://"));
        if item.kind == "remote" && remote_url.is_none() {
            reader.notes.push(CvrImportNote::LocalProfileSkipped {
                name: item.name.clone(),
            });
            continue;
        }
        if let Some(url) = remote_url.as_deref()
            && existing_urls.contains(url)
        {
            reader.notes.push(CvrImportNote::ProfileAlreadyPresent {
                name: item.name.clone(),
            });
            continue;
        }

        let yaml = reader.profile_file(&item.file);
        match (&yaml, remote_url.is_some()) {
            (None, true) => reader.notes.push(CvrImportNote::RemoteProfileNeedsRefresh {
                name: item.name.clone(),
            }),
            (None, false) => {
                reader.notes.push(CvrImportNote::LocalProfileSkipped {
                    name: item.name.clone(),
                });
                continue;
            }
            (Some(text), false) => {
                let contents = local_contents.get_or_insert_with(|| {
                    current
                        .profiles
                        .iter()
                        .filter(|entry| matches!(entry.source, ProfileSource::Local))
                        .filter_map(existing_profile_yaml)
                        .collect()
                });
                if contents
                    .iter()
                    .any(|existing| existing.trim() == text.trim())
                {
                    reader.notes.push(CvrImportNote::ProfileAlreadyPresent {
                        name: item.name.clone(),
                    });
                    continue;
                }
            }
            (Some(_), true) => {}
        }

        let enhancement = |reader: &mut Reader<'_>, key: &str| -> Option<String> {
            let uid = get_str(&item.option, key)?;
            let target = by_uid.get(uid)?;
            reader.profile_file(&target.file)
        };
        let merge_text = enhancement(reader, "merge");
        let script = enhancement(reader, "script").and_then(|text| meaningful_script(&text));
        let mut sequences = Vec::new();
        for (kind, prepend_key, append_key) in SEQUENCE_KINDS {
            if let Some(text) = enhancement(reader, kind) {
                sequences.push((text, prepend_key, append_key));
            }
        }
        let merge_yaml = build_profile_merge(
            &item.name,
            merge_text.as_deref(),
            &sequences,
            &mut reader.notes,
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

        plan.profiles.push(CvrProfilePlan {
            cvr_uid: item.uid.clone(),
            name: item.name.clone(),
            source,
            yaml,
            merge_yaml,
            script,
            web_page_url: item
                .home
                .clone()
                .filter(|url| url.starts_with("http://") || url.starts_with("https://")),
            updated_at_unix_secs: item.updated.filter(|t| *t > 0),
            usage,
            current: current_uid == Some(item.uid.as_str()),
        });
    }
}

/// Merge text worth importing: `None` for empty documents (CVR creates one per profile).
fn meaningful_merge(text: &str) -> Option<String> {
    match parse_mapping(text) {
        Ok(map) if map.is_empty() => None,
        _ => Some(text.to_owned()),
    }
}

/// Script text worth importing: `None` when blank or CVR's untouched default template.
fn meaningful_script(text: &str) -> Option<String> {
    let code: String = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//"))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let template = code == "functionmain(config,profileName){returnconfig;}"
        || code == "functionmain(config){returnconfig;}";
    (!code.is_empty() && !template).then(|| text.to_owned())
}

/// Combines a profile's Merge with its Rules / Proxies / Groups sequence enhancements.
///
/// CVR applies sequences after Merge; Verve's Merge `prepend-*` / `append-*` / `delete-*` keys
/// run after the deep merge too (delete first, as in CVR), so sequence items are prepended
/// before (and appended after) any such keys already present and `delete` lists become
/// `delete-*` keys. The Merge text is kept verbatim when there is nothing to convert.
fn build_profile_merge(
    name: &str,
    merge_text: Option<&str>,
    sequences: &[(String, &str, &str)],
    notes: &mut Vec<CvrImportNote>,
) -> Option<String> {
    let mut additions: Vec<(String, Vec<Value>, bool)> = Vec::new();
    for (text, prepend_key, append_key) in sequences {
        let Ok(seq) = parse_mapping(text) else {
            notes.push(CvrImportNote::Unparsable {
                file: format!("{name} ({prepend_key})"),
                error: "sequence enhancement is not a YAML mapping".into(),
            });
            continue;
        };
        let list = |key: &str| {
            get(&seq, key)
                .and_then(Value::as_sequence)
                .cloned()
                .unwrap_or_default()
        };
        let (prepend, append, delete) = (list("prepend"), list("append"), list("delete"));
        if !delete.is_empty() {
            let delete_key = prepend_key.replacen("prepend-", "delete-", 1);
            additions.push((delete_key, delete, false));
        }
        if !prepend.is_empty() {
            additions.push(((*prepend_key).to_owned(), prepend, true));
        }
        if !append.is_empty() {
            additions.push(((*append_key).to_owned(), append, false));
        }
    }
    if additions.is_empty() {
        return merge_text.and_then(meaningful_merge);
    }

    let mut merge = match merge_text.map(parse_mapping) {
        None => Mapping::new(),
        Some(Ok(map)) => map,
        Some(Err(error)) => {
            // Never rewrite (and lose) a Merge that cannot be parsed; skip the sequences.
            notes.push(CvrImportNote::Unparsable {
                file: format!("{name} (merge)"),
                error,
            });
            return merge_text.map(str::to_owned);
        }
    };
    for (key, items, prepend) in additions {
        let slot = merge
            .entry(Value::from(key.as_str()))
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
    notes.push(CvrImportNote::SequencesConverted {
        name: name.to_owned(),
    });
    Some(to_yaml(&merge))
}

// -------------------------------------------------------------------------------------------
// dns_config.yaml

fn plan_dns(
    text: &str,
    verge: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<CvrImportNote>,
) -> Option<DnsConfig> {
    let mut doc = match parse_mapping(text) {
        Ok(doc) => doc,
        Err(error) => {
            notes.push(CvrImportNote::Unparsable {
                file: "dns_config.yaml".into(),
                error,
            });
            return None;
        }
    };
    if !get(&doc, "dns").is_some_and(Value::is_mapping) {
        return None;
    }
    // Verve's raw DNS YAML accepts CVR's `dns:` + `hosts:` layout directly; drop anything else
    // and a `hosts` value that is not a mapping (CVR writes `[]` for an empty list).
    doc.retain(|key, value| match key.as_str() {
        Some("dns") => true,
        Some("hosts") => value.is_mapping(),
        _ => false,
    });
    if get(&doc, "hosts")
        .and_then(Value::as_mapping)
        .is_some_and(Mapping::is_empty)
    {
        doc.remove("hosts");
    }

    let mut dns = current.dns.clone();
    dns.mode = "yaml".into();
    dns.raw_yaml = to_yaml(&doc);
    dns.enabled = dns_override_enabled(verge);
    Some(dns)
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
// verge.yaml + config.yaml

fn plan_network(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    notes: &mut Vec<CvrImportNote>,
) -> CvrNetworkPlan {
    let mut mixed_port = current.mixed_port;
    let cvr_port = get_u64(verge, "verge_mixed_port")
        .or_else(|| get_u64(config, "mixed-port"))
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0);
    if let Some(port) = cvr_port
        && port != current.mixed_port
    {
        if port_free(port) {
            mixed_port = port;
        } else {
            notes.push(CvrImportNote::PortKept {
                port,
                kept: current.mixed_port,
            });
        }
    }

    if [
        "enable_system_proxy",
        "enable_tun_mode",
        "enable_auto_launch",
    ]
    .into_iter()
    .any(|key| get_bool(verge, key) == Some(true))
    {
        notes.push(CvrImportNote::SwitchesSkipped);
    }

    let system_proxy_bypass = get_str(verge, "system_proxy_bypass").map_or_else(
        || current.system_proxy_bypass.clone(),
        |raw| {
            raw.split([',', ';', '\n'])
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect()
        },
    );

    let mut tun = current.tun.clone();
    if let Some(cvr_tun) = get(config, "tun").and_then(Value::as_mapping) {
        if let Some(stack) = get_str(cvr_tun, "stack").map(str::to_ascii_lowercase)
            && matches!(stack.as_str(), "system" | "gvisor" | "mixed")
        {
            tun.stack = stack;
        }
        if let Some(v) = get_bool(cvr_tun, "auto-route") {
            tun.auto_route = v;
        }
        if let Some(v) = get_bool(cvr_tun, "strict-route") {
            tun.strict_route = v;
        }
        if let Some(list) = get(cvr_tun, "dns-hijack").and_then(string_list)
            && !list.is_empty()
        {
            tun.dns_hijack = list;
        }
        if let Some(mtu) = get_u64(cvr_tun, "mtu")
            .and_then(|mtu| u16::try_from(mtu).ok())
            .filter(|mtu| *mtu >= 1280)
        {
            tun.mtu = mtu;
        }
        if let Some(list) = get(cvr_tun, "route-exclude-address").and_then(string_list) {
            tun.route_exclude_address = list;
        }
    }

    CvrNetworkPlan {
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

fn plan_preferences(
    verge: &Mapping,
    config: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<CvrImportNote>,
) -> CvrPreferencesPlan {
    let mut prefs = CvrPreferencesPlan {
        theme_mode: get_str(verge, "theme_mode")
            .map(str::to_ascii_lowercase)
            .filter(|mode| matches!(mode.as_str(), "system" | "light" | "dark")),
        ..CvrPreferencesPlan::default()
    };
    if let Some(language) = get_str(verge, "language") {
        match language.to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zhcn" => prefs.locale = Some("zh-CN".into()),
            "en" | "en-us" => prefs.locale = Some("en-US".into()),
            _ => notes.push(CvrImportNote::UnknownLanguage(language.to_owned())),
        }
    }
    prefs.theme_seed_color = get(verge, "theme_setting")
        .and_then(Value::as_mapping)
        .and_then(|theme| get_str(theme, "primary_color"))
        .and_then(parse_hex_rgb)
        .map(|rgb| 0xFF00_0000 | rgb);
    prefs.hotkeys = plan_hotkeys(verge, current, notes);

    let log_level =
        get_str(config, "log-level").and_then(|level| match level.to_ascii_lowercase().as_str() {
            "silent" | "error" => Some("error"),
            "warning" | "warn" => Some("warning"),
            "info" => Some("info"),
            "debug" => Some("debug"),
            _ => None,
        });
    let unified_delay = get_bool(config, "unified-delay");
    let auto_close = get_bool(verge, "auto_close_connection");
    let test_url = get_str(verge, "default_latency_test")
        .filter(|url| url.starts_with("http://") || url.starts_with("https://"));
    let timeout = get_u64(verge, "default_latency_timeout").filter(|ms| *ms > 0);
    if log_level.is_some()
        || unified_delay.is_some()
        || auto_close.is_some()
        || test_url.is_some()
        || timeout.is_some()
    {
        prefs.kernel = Some(CvrKernelPlan {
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

/// `#RGB` or `#RRGGBB` (alpha ignored) as `0xRRGGBB`.
fn parse_hex_rgb(text: &str) -> Option<u32> {
    let digits = text.trim().strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full: String = match digits.len() {
        3 | 4 => digits[..3].chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => digits[..6].to_owned(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok()
}

fn plan_hotkeys(
    verge: &Mapping,
    current: &SyncableConfig,
    notes: &mut Vec<CvrImportNote>,
) -> Option<HotkeysConfig> {
    let enabled = get_bool(verge, "enable_global_hotkey");
    let list = get(verge, "hotkeys").and_then(Value::as_sequence);
    if enabled.is_none() && list.is_none() {
        return None;
    }
    let mut hotkeys = current.hotkeys.clone();
    if let Some(enabled) = enabled {
        hotkeys.enabled = enabled;
    }
    let mut used: HashSet<String> = HashSet::new();
    for entry in list.into_iter().flatten().filter_map(Value::as_str) {
        let mapped = entry.split_once(',').and_then(|(func, key)| {
            let target = HOTKEY_ACTIONS
                .iter()
                .find(|(name, _)| *name == func.trim())?
                .1;
            let key = key
                .trim()
                .replace("CommandOrControl", "Ctrl")
                .replace("CmdOrControl", "Ctrl")
                .replace("CmdOrCtrl", "Ctrl");
            Some((target, normalize_hotkey_shortcut(&key).ok()?))
        });
        let Some((target, key)) = mapped.filter(|(_, key)| !used.contains(key)) else {
            notes.push(CvrImportNote::UnmappedHotkey(entry.to_owned()));
            continue;
        };
        used.insert(key.clone());
        let slot = match target {
            HotkeyTarget::Window => &mut hotkeys.toggle_window,
            HotkeyTarget::SystemProxy => &mut hotkeys.toggle_system_proxy,
            HotkeyTarget::Tun => &mut hotkeys.toggle_tun,
        };
        *slot = Some(key);
    }
    // Keep Verve-only bindings unless they now collide with an imported key.
    for slot in [&mut hotkeys.cycle_proxy_mode, &mut hotkeys.restart_kernel] {
        if slot.as_ref().is_some_and(|key| used.contains(key)) {
            *slot = None;
        }
    }
    let mut validated = hotkeys.clone();
    validated.normalize_and_validate().ok().map(|()| validated)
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
    fn hex_colors_parse_short_long_and_alpha_forms() {
        assert_eq!(parse_hex_rgb("#1867C0"), Some(0x1867C0));
        assert_eq!(parse_hex_rgb("#abc"), Some(0xAABBCC));
        assert_eq!(parse_hex_rgb("#1867C0FF"), Some(0x1867C0));
        assert_eq!(parse_hex_rgb("1867C0"), None);
        assert_eq!(parse_hex_rgb("#12"), None);
    }

    #[test]
    fn default_script_templates_and_empty_merges_are_not_meaningful() {
        let template = "// Define main function (script entry)\n\nfunction main(config, profileName) {\n  return config;\n}\n";
        assert_eq!(meaningful_script(template), None);
        assert_eq!(meaningful_script("  \n"), None);
        assert!(meaningful_script("function main(c) { c.mode = 'rule'; return c; }").is_some());
        assert_eq!(meaningful_merge("# only comments\n"), None);
        assert!(meaningful_merge("profile:\n  store-selected: true\n").is_some());
    }

    #[test]
    fn sequences_are_prepended_and_appended_around_existing_merge_keys() {
        let mut notes = Vec::new();
        let merge = build_profile_merge(
            "Sub",
            Some("prepend-rules:\n  - DOMAIN,a.com,DIRECT\nmode: rule\n"),
            &[(
                "prepend:\n  - DOMAIN,b.com,PROXY\nappend:\n  - MATCH,DIRECT\ndelete:\n  - x\n"
                    .to_owned(),
                "prepend-rules",
                "append-rules",
            )],
            &mut notes,
        )
        .expect("merge produced");
        let map = parse_mapping(&merge).unwrap();
        let prepend = string_list(map.get("prepend-rules").unwrap()).unwrap();
        assert_eq!(prepend, ["DOMAIN,b.com,PROXY", "DOMAIN,a.com,DIRECT"]);
        assert_eq!(
            string_list(map.get("append-rules").unwrap()).unwrap(),
            ["MATCH,DIRECT"]
        );
        assert_eq!(get_str(&map, "mode"), Some("rule"));
        assert!(notes.contains(&CvrImportNote::SequencesConverted { name: "Sub".into() }));
        assert_eq!(
            string_list(map.get("delete-rules").unwrap()).unwrap(),
            ["x"]
        );
    }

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
    fn unsafe_file_names_are_rejected() {
        for bad in ["", "..", "../x.yaml", "a/b.yaml", "a\\b.yaml", "C:x.yaml"] {
            assert!(!is_safe_file_name(bad), "{bad}");
        }
        assert!(is_safe_file_name("RjERMed14PyX.yaml"));
    }
}
