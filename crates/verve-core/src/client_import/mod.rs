//! Read-only multi-client migration planner for importing data from other Clash/Mihomo clients.
//!
//! [`read_client_import_plan`] only reads the source client's files (directory or `.zip` backup
//! archive) and never writes to the source location. The coordinator applies a plan part by part
//! through the regular Verve handlers after backing up Verve's own data (see
//! [`crate::MaintenanceCommand::ApplyClientImport`]).

mod cfw;
mod clash_mi;
mod common;
mod flclash;
mod gui_for_clash;
mod party;
mod review;
pub use review::{RoutingCount, RoutingReview, RoutingVariants};
mod verge;

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;
use verve_config::{
    DnsConfig, HotkeysConfig, ProfileEntry, ProfileSource, SnifferMode, SyncableConfig, TunConfig,
};

use crate::error::CoreError;

use self::common::{ReadContext, SourceReader};

/// Placeholder profile written for a remote profile whose source file is missing (or does not
/// contain a complete Mihomo config); it is refreshed from its URL right after the import.
pub const MISSING_REMOTE_PLACEHOLDER_YAML: &str = "proxies: []\nproxy-groups: []\nrules: []\n";

/// Maximum size of Nyanpasu's `storage-location.yaml` probed during default directory discovery.
const MAX_LOCATION_FILE_BYTES: u64 = 64 * 1024;

/// Maximum size of FlClash's `shared_preferences.json` scanned during directory detection.
const MAX_PREFS_PROBE_BYTES: u64 = 16 * 1024 * 1024;

/// Supported external Clash/Mihomo clients that Verve can import from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportClient {
    /// Clash Verge Rev (`clash-verge-rev/clash-verge-rev`).
    ClashVergeRev,
    /// Clash Party / Mihomo Party (`mihomo-party-org/clash-party`).
    ClashParty,
    /// Sparkle (`xishang0128/sparkle`).
    Sparkle,
    /// Clash Nyanpasu (`libnyanpasu/clash-nyanpasu`).
    ClashNyanpasu,
    /// Original Clash Verge (`zzzgydi/clash-verge`).
    ClashVerge,
    /// FlClash (`chen08209/FlClash`).
    FlClash,
    /// Clash for Windows (CFW).
    ClashForWindows,
    /// Clash Mi (`KaringX/clashmi`).
    ClashMi,
    /// GUI.for.Clash (`GUI-for-Cores/GUI.for.Clash`).
    GuiForClash,
}

impl ImportClient {
    /// All supported clients in canonical UI display order.
    pub const ALL: [Self; 9] = [
        Self::ClashVergeRev,
        Self::ClashParty,
        Self::Sparkle,
        Self::ClashNyanpasu,
        Self::ClashVerge,
        Self::FlClash,
        Self::ClashForWindows,
        Self::ClashMi,
        Self::GuiForClash,
    ];

    /// Stable kebab-case identifier used in element IDs, backup folder names, and serialization.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClashVergeRev => "clash-verge-rev",
            Self::ClashParty => "clash-party",
            Self::Sparkle => "sparkle",
            Self::ClashNyanpasu => "clash-nyanpasu",
            Self::ClashVerge => "clash-verge",
            Self::FlClash => "flclash",
            Self::ClashForWindows => "clash-for-windows",
            Self::ClashMi => "clash-mi",
            Self::GuiForClash => "gui-for-clash",
        }
    }

    /// Human-readable display name shown in UI menus, sheet headers, and diagnostics.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClashVergeRev => "Clash Verge Rev",
            Self::ClashParty => "Clash Party / Mihomo Party",
            Self::Sparkle => "Sparkle",
            Self::ClashNyanpasu => "Clash Nyanpasu",
            Self::ClashVerge => "Clash Verge",
            Self::FlClash => "FlClash",
            Self::ClashForWindows => "Clash for Windows",
            Self::ClashMi => "Clash Mi",
            Self::GuiForClash => "GUI.for.Clash",
        }
    }

    /// Returns `true` when this client also supports importing directly from a `.zip` backup
    /// archive (for example FlClash `backup.zip` or Clash Mi `*.backup.zip`).
    pub const fn accepts_zip_archive(self) -> bool {
        matches!(self, Self::FlClash | Self::ClashMi)
    }

    /// Platform-appropriate placeholder hint for the client's default data directory.
    pub const fn default_path_hint(self) -> &'static str {
        #[cfg(windows)]
        {
            match self {
                Self::ClashVergeRev => "%APPDATA%\\io.github.clash-verge-rev.clash-verge-rev",
                Self::ClashParty => "%APPDATA%\\mihomo-party",
                Self::Sparkle => "%APPDATA%\\sparkle",
                Self::ClashNyanpasu => "%APPDATA%\\Clash Nyanpasu\\config",
                Self::ClashVerge => "%USERPROFILE%\\.config\\clash-verge",
                Self::FlClash => "%APPDATA%\\com.follow\\clash",
                Self::ClashForWindows => "%USERPROFILE%\\.config\\clash",
                Self::ClashMi => "%APPDATA%\\clashmi\\clashmi",
                Self::GuiForClash => "%LOCALAPPDATA%\\GUI.for.Clash",
            }
        }
        #[cfg(target_os = "macos")]
        {
            match self {
                Self::ClashVergeRev => {
                    "~/Library/Application Support/io.github.clash-verge-rev.clash-verge-rev"
                }
                Self::ClashParty => "~/Library/Application Support/mihomo-party",
                Self::Sparkle => "~/Library/Application Support/sparkle",
                Self::ClashNyanpasu => "~/Library/Application Support/Clash Nyanpasu/config",
                Self::ClashVerge => "~/.config/clash-verge",
                Self::FlClash => "~/Library/Application Support/com.follow.clash",
                Self::ClashForWindows => "~/.config/clash",
                Self::ClashMi => "~/Library/Application Support/clashmi/clashmi",
                Self::GuiForClash => "~/Library/Caches/GUI.for.Clash",
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            match self {
                Self::ClashVergeRev => "~/.local/share/io.github.clash-verge-rev.clash-verge-rev",
                Self::ClashParty => "~/.config/mihomo-party",
                Self::Sparkle => "~/.config/sparkle",
                Self::ClashNyanpasu => "~/.config/Clash Nyanpasu/config",
                Self::ClashVerge => "~/.config/clash-verge",
                Self::FlClash => "~/.local/share/com.follow.clash",
                Self::ClashForWindows => "~/.config/clash",
                Self::ClashMi => "~/.local/share/clashmi/clashmi",
                Self::GuiForClash => "~/.cache/GUI.for.Clash",
            }
        }
    }

    /// Ordered candidate default data directories for this client on the current platform.
    pub fn candidate_default_dirs(self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut push_unique = |path: PathBuf| {
            if !out.contains(&path) {
                out.push(path);
            }
        };

        match self {
            Self::ClashVergeRev => {
                if let Some(base) = roaming_data_dir() {
                    push_unique(base.join("io.github.clash-verge-rev.clash-verge-rev"));
                }
            }
            Self::ClashParty => {
                if let Some(base) = config_dir() {
                    push_unique(base.join("mihomo-party"));
                    push_unique(base.join("Clash Party"));
                }
            }
            Self::Sparkle => {
                if let Some(base) = config_dir() {
                    push_unique(base.join("sparkle"));
                }
            }
            Self::ClashNyanpasu => {
                let default_config = config_dir().map(|b| b.join("Clash Nyanpasu").join("config"));
                if let Some(ref cfg_dir) = default_config {
                    for custom in read_nyanpasu_storage_location(cfg_dir) {
                        push_unique(custom);
                    }
                }
                if let Some(reg_dir) = read_nyanpasu_registry_app_dir() {
                    push_unique(reg_dir.clone());
                    push_unique(reg_dir.join("config"));
                }
                if let Some(cfg_dir) = default_config {
                    push_unique(cfg_dir);
                }
                if let Some(home) = home_dir() {
                    push_unique(home.join(".config").join("clash-nyanpasu"));
                }
            }
            Self::ClashVerge => {
                if let Some(home) = home_dir() {
                    push_unique(home.join(".config").join("clash-verge"));
                }
            }
            Self::FlClash => {
                if let Some(base) = roaming_data_dir() {
                    if cfg!(windows) {
                        push_unique(base.join("com.follow").join("clash"));
                    } else {
                        push_unique(base.join("com.follow.clash"));
                        push_unique(base.join("com.follow").join("clash"));
                    }
                }
            }
            Self::ClashForWindows => {
                if let Some(home) = home_dir() {
                    push_unique(home.join(".config").join("clash"));
                }
            }
            Self::ClashMi => {
                if let Some(base) = roaming_data_dir() {
                    push_unique(base.join("clashmi").join("clashmi"));
                    push_unique(base.join("clashmi"));
                }
            }
            Self::GuiForClash => {
                if let Some(base) = local_cache_dir() {
                    push_unique(base.join("GUI.for.Clash"));
                }
            }
        }

        out
    }

    /// Resolves `dir` (or a recognized portable/nested subfolder inside `dir`) to the directory
    /// holding this client's configuration files, if it matches this client's layout.
    pub fn resolve_data_dir(self, dir: &Path) -> Option<PathBuf> {
        if !dir.is_dir() {
            return None;
        }
        if looks_like_dir_direct(self, dir) {
            return Some(dir.to_path_buf());
        }
        let nested_candidates: &[&[&str]] = match self {
            Self::ClashVergeRev => &[
                &[".config"],
                &[".config", "io.github.clash-verge-rev.clash-verge-rev"],
                &[".config", "clash-verge"],
            ],
            Self::FlClash => &[],
            Self::ClashParty | Self::Sparkle | Self::ClashForWindows | Self::GuiForClash => {
                &[&["data"]]
            }
            Self::ClashNyanpasu => &[&["config"], &[".config", "clash-nyanpasu"]],
            Self::ClashVerge => &[&[".config", "clash-verge"]],
            Self::ClashMi => &[&["clashmi"], &["portable"]],
        };
        for segments in nested_candidates {
            let mut sub = dir.to_path_buf();
            for seg in *segments {
                sub.push(seg);
            }
            if sub.is_dir() && looks_like_dir_direct(self, &sub) {
                return Some(sub);
            }
        }
        None
    }

    /// Returns `true` when `dir` (or a recognized portable/nested subfolder) holds this client's
    /// configuration files.
    pub fn looks_like_dir(self, dir: &Path) -> bool {
        self.resolve_data_dir(dir).is_some()
    }

    /// Returns `true` when `path` is a valid directory or supported `.zip` backup archive for
    /// this client.
    pub fn looks_like_source(self, path: &Path) -> bool {
        if path.is_dir() {
            return self.looks_like_dir(path);
        }
        if path.is_file() && self.accepts_zip_archive() {
            return common::looks_like_client_zip(self, path);
        }
        false
    }

    /// Returns the first candidate default directory that exists and matches this client's layout.
    pub fn detect_default_dir(self) -> Option<PathBuf> {
        self.candidate_default_dirs()
            .into_iter()
            .find_map(|dir| self.resolve_data_dir(&dir))
    }

    /// Returns the detected default data directory if present, otherwise the primary canonical
    /// default path for this client on the current platform.
    pub fn default_data_dir(self) -> Option<PathBuf> {
        self.detect_default_dir()
            .or_else(|| self.candidate_default_dirs().into_iter().next())
    }
}

/// Probes every [`ImportClient`] in display order and returns those whose default data directory
/// is present on disk.
pub fn detect_installed_clients() -> Vec<(ImportClient, PathBuf)> {
    ImportClient::ALL
        .into_iter()
        .filter_map(|client| client.detect_default_dir().map(|dir| (client, dir)))
        .collect()
}

/// Independently applied parts of a client import; a failing part never blocks the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ClientImportPart {
    /// Remote and local profiles with their per-profile Merge / Script overrides.
    Profiles,
    /// Global Merge YAML and global Script.
    GlobalOverrides,
    /// DNS override configuration.
    Dns,
    /// Mixed port, LAN/IPv6, system proxy bypass & guard, and TUN parameters.
    Network,
    /// Theme, language, accent color, hotkeys, log level, and latency test defaults.
    Preferences,
}

impl ClientImportPart {
    /// Every part in apply order.
    pub const ALL: [Self; 5] = [
        Self::Profiles,
        Self::GlobalOverrides,
        Self::Dns,
        Self::Network,
        Self::Preferences,
    ];
}

/// Resolution of a FlClash source label after profile filtering and deduplication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlClashSource {
    /// Source profile with an available YAML document.
    Standalone(i64),
    /// Source profile without cached YAML.
    NeedsRefresh(i64),
    /// Resolved profile absent from the final plan.
    Excluded(i64),
    /// Several profiles share this label.
    Ambiguous,
    /// No profile has this label.
    Missing,
}

/// Ordered, credential-free details for one skipped FlClash composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlClashReference {
    /// One entry in the group's provider list.
    Entry {
        /// Original group ID.
        group: i64,
        /// One-based reference position within the group.
        position: usize,
        /// Resolution against the final plan.
        source: FlClashSource,
    },
    /// The group's reference list could not be decoded.
    UnreadableGroup(i64),
    /// The composition metadata could not be read.
    UnreadableMetadata,
    /// The composition has no profile references.
    Empty,
    /// More references exist than the report can show.
    Truncated,
}

/// Something the user should know about an import plan or its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientImportNote {
    /// FlClash custom profiles are skipped. Only standalone sources may be imported.
    FlClashCompositionSkipped {
        /// Original numeric profile ID when available.
        profile: Option<i64>,
        /// SQLite group references in source order.
        references: Vec<FlClashReference>,
    },
    /// A source file could not be read; the part that depends on it is skipped.
    UnreadableFile {
        /// File name relative to the source directory or archive.
        file: String,
        /// Read error.
        error: String,
    },
    /// A source file is not valid YAML/JSON/SQLite of the expected shape; it is skipped.
    Unparsable {
        /// File name relative to the source directory or archive.
        file: String,
        /// Parse error.
        error: String,
    },
    /// A local profile has no readable file and is not imported.
    LocalProfileSkipped {
        /// Profile name.
        name: String,
    },
    /// A remote profile has no readable (or complete) file; it is imported and refreshed from its
    /// URL.
    RemoteProfileNeedsRefresh {
        /// Profile name.
        name: String,
    },
    /// A profile with the same subscription URL (or identical local content) already exists.
    ProfileAlreadyPresent {
        /// Profile name.
        name: String,
    },
    /// The profile's sequence/rule enhancements were converted into its Merge
    /// `prepend-*` / `append-*` / `delete-*` keys.
    SequencesConverted {
        /// Profile name.
        name: String,
    },
    /// The source client's mixed port is in use by another program; Verve keeps its current port.
    PortKept {
        /// Source client's port.
        port: u16,
        /// Port Verve keeps.
        kept: u16,
    },
    /// System proxy, TUN, and auto-launch switches are not imported; turn them on in Verve.
    SwitchesSkipped,
    /// The source client's UI language has no Verve translation.
    UnknownLanguage(String),
    /// A source hotkey has no Verve action or an unrecognized key combination.
    UnmappedHotkey(String),
    /// Unsupported source settings that are not imported (WebDAV, PAC, tray, plugins, ...).
    SettingsIgnored(Vec<String>),
    /// Activating the source client's current profile failed after import.
    ActivateFailed(String),
    /// A source override script uses an incompatible runtime or signature and was skipped.
    IncompatibleScript {
        /// Script or profile name.
        name: String,
        /// Explanation of why the script could not be imported verbatim.
        reason: String,
    },
    /// Multiple source YAML overrides were combined into a single Verve Merge YAML target.
    OverridesCombined {
        /// Target name (for example `"Global"` or a profile name).
        target: String,
        /// Number of source overrides combined.
        count: usize,
    },
    /// A source feature or setting could only be partially mapped into Verve.
    PartialMapping {
        /// Concise description of the partial mapping or caveat.
        detail: String,
    },
    /// An imported remote profile preserves disabled TLS certificate verification from the source
    /// client; surfaced as a security reminder.
    AcceptInvalidCertsEnabled {
        /// Profile name.
        name: String,
    },
}

/// One profile to import from an external client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientProfilePlan {
    /// Source client's item identifier (UID, ID, or filename).
    pub source_id: String,
    /// Display name.
    pub name: String,
    /// Remote subscription settings or local origin.
    pub source: ProfileSource,
    /// Profile YAML; `None` for a remote profile that must be refreshed from its URL after import.
    pub yaml: Option<String>,
    /// Per-profile Merge YAML (including converted sequence/rule enhancements).
    pub merge_yaml: Option<String>,
    /// Per-profile JS Script (`function main(config)`).
    pub script: Option<String>,
    /// Provider homepage URL, if recorded by the source client.
    pub web_page_url: Option<String>,
    /// Last update time recorded by the source client (Unix seconds).
    pub updated_at_unix_secs: Option<i64>,
    /// Subscription usage recorded by the source client: `(upload, download, total, expire)`.
    pub usage: Option<(u64, u64, Option<u64>, Option<i64>)>,
    /// Whether this was the source client's active profile.
    pub current: bool,
}

/// Network settings to apply (complete values, starting from Verve's current settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientNetworkPlan {
    /// Mixed port (kept at Verve's value when the source port is in use).
    pub mixed_port: u16,
    /// `allow-lan`.
    pub allow_lan: bool,
    /// `ipv6`.
    pub ipv6: bool,
    /// Custom system proxy bypass entries.
    pub system_proxy_bypass: Vec<String>,
    /// Whether the OS default bypass list is merged in.
    pub use_default_bypass: bool,
    /// System proxy guard enabled flag.
    pub sysproxy_guard_enabled: bool,
    /// System proxy guard interval in seconds.
    pub sysproxy_guard_interval_secs: u64,
    /// TUN parameters (the TUN switch itself is never imported).
    pub tun: TunConfig,
}

/// Kernel behaviour defaults to apply (complete values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientKernelPlan {
    /// Kernel log level (`debug`, `info`, `warning`, or `error`).
    pub log_level: String,
    /// `unified-delay`.
    pub unified_delay: bool,
    /// Close connections when switching nodes.
    pub auto_close_connections: bool,
    /// Latency test URL.
    pub default_delay_test_url: String,
    /// Latency test timeout in milliseconds.
    pub default_delay_test_timeout_ms: u64,
    /// Optional Mihomo `tcp-concurrent` override; `None` preserves Verve's current setting (`true` by default).
    #[serde(default)]
    pub tcp_concurrent: Option<bool>,
    /// Optional domain sniffing policy (`auto`, `on`, or `off`); `None` preserves Verve's current setting.
    #[serde(default)]
    pub sniffer_mode: Option<SnifferMode>,
    /// Optional Mihomo `find-process-mode` (`strict`, `always`, or `off`); `None` preserves Verve's current setting.
    #[serde(default)]
    pub find_process_mode: Option<String>,
}

/// Appearance, hotkey, and kernel defaults to apply; `None` fields are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPreferencesPlan {
    /// `system`, `light`, or `dark`.
    pub theme_mode: Option<String>,
    /// `zh-CN` or `en-US`.
    pub locale: Option<String>,
    /// Accent color as ARGB (`0xFFRRGGBB`).
    pub theme_seed_color: Option<u32>,
    /// Global hotkeys.
    pub hotkeys: Option<HotkeysConfig>,
    /// Kernel behaviour defaults.
    pub kernel: Option<ClientKernelPlan>,
}

impl ClientPreferencesPlan {
    /// Returns `true` when no preference fields were extracted from the source client.
    pub fn is_empty(&self) -> bool {
        self.theme_mode.is_none()
            && self.locale.is_none()
            && self.theme_seed_color.is_none()
            && self.hotkeys.is_none()
            && self.kernel.is_none()
    }
}

/// An optional local base backed by imported FlClash profile IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlClashComposition {
    /// Original custom profile identifier.
    pub id: i64,
    /// Display name for the new local base.
    pub name: String,
    /// Number of groups in the converted base.
    pub group_count: usize,
    /// Number of active rules, including the final match.
    pub rule_count: usize,
    /// Requires an explicit selection after scanning.
    pub selected: bool,
    pub(crate) yaml: String,
    pub(crate) bindings: Vec<verve_config::composition::NodeSource>,
}

impl FlClashComposition {
    /// IDs in the original database, in provider order.
    pub fn sources(&self) -> impl Iterator<Item = &str> {
        self.bindings.iter().map(|s| s.profile_id.as_str())
    }
    pub(crate) fn verify(&self, profiles: &[ClientProfilePlan]) -> bool {
        verve_compiler::composition::compose_nodes(
            &self.id.to_string(),
            &self.yaml,
            &self.bindings,
            |id| profiles.iter().find(|p| p.source_id == id)?.yaml.as_deref(),
        )
        .is_ok()
    }
}

/// Read-only import plan computed from an external client's data directory or `.zip` backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientImportPlan {
    /// Source client this plan was parsed for.
    pub client: ImportClient,
    /// Resolved data directory or `.zip` archive path the plan was read from.
    pub source_dir: PathBuf,
    /// Profiles to import, in source order.
    pub profiles: Vec<ClientProfilePlan>,
    /// Optional, fully resolved custom profiles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compositions: Vec<FlClashComposition>,
    /// Ephemeral comparisons in profile order, populated by the coordinator.
    #[serde(skip)]
    pub reviews: Vec<RoutingVariants>,
    /// Global Merge YAML.
    pub global_merge: Option<String>,
    /// Global Script.
    pub global_script: Option<String>,
    /// DNS override.
    pub dns: Option<DnsConfig>,
    /// Network settings.
    pub network: Option<ClientNetworkPlan>,
    /// Appearance, hotkeys, and kernel defaults.
    pub preferences: Option<ClientPreferencesPlan>,
    /// Notes found while reading and planning.
    pub notes: Vec<ClientImportNote>,
}

impl ClientImportPlan {
    /// Creates an empty plan for `client` and `source_dir`.
    pub fn new(client: ImportClient, source_dir: PathBuf) -> Self {
        Self {
            client,
            source_dir,
            profiles: Vec::new(),
            compositions: Vec::new(),
            reviews: Vec::new(),
            global_merge: None,
            global_script: None,
            dns: None,
            network: None,
            preferences: None,
            notes: Vec::new(),
        }
    }

    /// Whether an explicitly selected composition replaces this skip report.
    pub fn replaces_skip_note(&self, note: &ClientImportNote) -> bool {
        let ClientImportNote::FlClashCompositionSkipped {
            profile: Some(id), ..
        } = note
        else {
            return false;
        };
        self.compositions.iter().any(|c| c.selected && c.id == *id)
    }

    /// Require every bound source to be part of the current selection.
    pub fn composition_available(&self, index: usize, selected: &BTreeSet<usize>) -> bool {
        self.compositions.get(index).is_some_and(|c| {
            c.sources().all(|id| {
                selected
                    .iter()
                    .filter_map(|i| self.profiles.get(*i))
                    .any(|p| p.source_id == id && p.yaml.is_some())
            })
        })
    }

    /// Clear dependent selections when any of their sources is deselected.
    pub fn reconcile_compositions(&mut self, selected: &BTreeSet<usize>) {
        for i in 0..self.compositions.len() {
            if self.compositions[i].selected && !self.composition_available(i, selected) {
                self.compositions[i].selected = false;
            }
        }
    }

    /// Project source notes onto a selection indexed by the original scan order.
    /// Only note metadata is copied. The plan retains the original YAML and scripts.
    pub fn selected_profile_notes(&self, selected: &BTreeSet<usize>) -> Vec<ClientImportNote> {
        let mut notes = self.notes.clone();
        if selected.len() == self.profiles.len()
            && selected.last().is_none_or(|i| *i < self.profiles.len())
        {
            return notes;
        }
        let profiles = selected
            .iter()
            .filter_map(|i| self.profiles.get(*i))
            .collect::<Vec<_>>();
        let names: HashSet<_> = profiles.iter().map(|p| p.name.as_str()).collect();
        let mut sources = HashSet::new();
        if self.client == ImportClient::FlClash {
            sources.extend(
                profiles
                    .iter()
                    .filter_map(|p| p.source_id.parse::<i64>().ok()),
            );
        }
        notes.retain_mut(|note| match note {
            ClientImportNote::FlClashCompositionSkipped { references, .. } => {
                for reference in references {
                    if let FlClashReference::Entry { source, .. } = reference
                        && let FlClashSource::Standalone(id) | FlClashSource::NeedsRefresh(id) =
                            *source
                        && !sources.contains(&id)
                    {
                        *source = FlClashSource::Excluded(id);
                    }
                }
                true
            }
            ClientImportNote::SequencesConverted { name }
                if name == "Global" && self.global_merge.is_some() =>
            {
                true
            }
            ClientImportNote::RemoteProfileNeedsRefresh { name }
            | ClientImportNote::SequencesConverted { name }
            | ClientImportNote::AcceptInvalidCertsEnabled { name } => names.contains(name.as_str()),
            _ => true,
        });
        notes
    }

    /// Consume the scan in source order, dropping unselected YAML and per-profile overrides.
    pub fn select_profiles(mut self, selected: &BTreeSet<usize>) -> Self {
        self.reconcile_compositions(selected);
        self.notes = self.selected_profile_notes(selected);
        let mut index = 0;
        self.reviews.retain(|_| {
            let keep = selected.contains(&index);
            index += 1;
            keep
        });
        index = 0;
        self.profiles.retain(|_| {
            let keep = selected.contains(&index);
            index += 1;
            keep
        });
        self
    }

    /// Parts this plan has something to import for, in apply order.
    pub fn available_parts(&self) -> Vec<ClientImportPart> {
        ClientImportPart::ALL
            .into_iter()
            .filter(|part| self.has_part(*part))
            .collect()
    }

    /// Whether this plan has something to import for `part`.
    pub fn has_part(&self, part: ClientImportPart) -> bool {
        match part {
            ClientImportPart::Profiles => !self.profiles.is_empty(),
            ClientImportPart::GlobalOverrides => {
                self.global_merge.is_some() || self.global_script.is_some()
            }
            ClientImportPart::Dns => self.dns.is_some(),
            ClientImportPart::Network => self.network.is_some(),
            ClientImportPart::Preferences => self.preferences.is_some(),
        }
    }
}

/// Outcome of applying a [`ClientImportPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientImportReport {
    /// Source client that was imported.
    pub client: ImportClient,
    /// Directory holding the backup of Verve's data taken before anything was changed.
    pub backup_dir: PathBuf,
    /// Parts applied successfully.
    pub applied: Vec<ClientImportPart>,
    /// Parts that failed with their error; Verve's data for these parts is unchanged.
    pub failed: Vec<(ClientImportPart, String)>,
    /// Names of imported profiles.
    pub imported_profiles: Vec<String>,
    /// IDs of imported remote profiles being refreshed from their URL.
    pub refreshing_profile_ids: Vec<String>,
    /// Plan notes plus notes produced while applying.
    pub notes: Vec<ClientImportNote>,
}

impl ClientImportReport {
    /// Creates a new report for `client` with `backup_dir` and initial plan notes.
    pub fn new(client: ImportClient, backup_dir: PathBuf, notes: Vec<ClientImportNote>) -> Self {
        Self {
            client,
            backup_dir,
            applied: Vec::new(),
            failed: Vec::new(),
            imported_profiles: Vec::new(),
            refreshing_profile_ids: Vec::new(),
            notes,
        }
    }
}

/// Reads an external client's data directory (or supported `.zip` backup archive) and computes a
/// read-only import plan against Verve's `current` settings.
///
/// - `port_free(port)` reports whether a port can be used (free, or already Verve's own);
/// - `existing_profile_yaml(entry)` returns the YAML of an existing Verve local profile so
///   identical local profiles are not imported twice.
///
/// A single unreadable or malformed file only adds a note; the call fails only when `source` does
/// not match the expected layout for `client`.
pub fn read_client_import_plan(
    client: ImportClient,
    source: &Path,
    current: &SyncableConfig,
    port_free: &dyn Fn(u16) -> bool,
    existing_profile_yaml: &dyn Fn(&ProfileEntry) -> Option<String>,
) -> Result<ClientImportPlan, CoreError> {
    let reader = SourceReader::open(client, source)?;
    let source_path = reader.root_path().to_path_buf();
    let mut ctx = ReadContext {
        source_path,
        reader,
        current,
        port_free,
        existing_profile_yaml,
        notes: Vec::new(),
    };
    let mut compositions = Vec::new();
    let mut plan = match client {
        ImportClient::ClashVergeRev | ImportClient::ClashNyanpasu | ImportClient::ClashVerge => {
            verge::read_plan(client, &mut ctx)?
        }
        ImportClient::ClashParty | ImportClient::Sparkle => party::read_plan(client, &mut ctx)?,
        ImportClient::ClashForWindows => cfw::read_plan(client, &mut ctx)?,
        ImportClient::FlClash => flclash::read_plan(client, &mut ctx, &mut compositions)?,
        ImportClient::ClashMi => clash_mi::read_plan(client, &mut ctx)?,
        ImportClient::GuiForClash => gui_for_clash::read_plan(client, &mut ctx)?,
    };
    plan.notes.extend(std::mem::take(&mut ctx.notes));
    finalize_client_import_plan(&mut plan);
    // Cached YAML validation and deduplication can change which sources survive.
    if !compositions.is_empty() {
        plan.compositions.retain(|c| c.verify(&plan.profiles));
        flclash::describe_compositions(compositions, &plan.profiles, &mut plan.notes);
    }
    Ok(plan)
}

/// Validates cached YAML, deduplicates profiles within the same source client, and notes local
/// file-based provider references that cannot be copied automatically.
fn finalize_client_import_plan(plan: &mut ClientImportPlan) {
    let mut kept: Vec<ClientProfilePlan> = Vec::with_capacity(plan.profiles.len());
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut seen_local_yaml: HashSet<String> = HashSet::new();

    for mut profile in std::mem::take(&mut plan.profiles) {
        // 1. Validate cached YAML so HTML error pages or corrupt files fall back to refresh
        //    (remote) or are skipped cleanly (local) instead of failing import/activation.
        let mut parsed_mapping: Option<serde_yaml_ng::Mapping> = None;
        if let Some(raw) = profile.yaml.as_deref() {
            match validate_cached_profile_yaml(raw) {
                Ok(map) => parsed_mapping = Some(map),
                Err(error) => match profile.source {
                    ProfileSource::Remote { .. } => {
                        profile.yaml = None;
                        let note = ClientImportNote::RemoteProfileNeedsRefresh {
                            name: profile.name.clone(),
                        };
                        if !plan.notes.contains(&note) {
                            plan.notes.push(note);
                        }
                    }
                    ProfileSource::Local => {
                        plan.notes.push(ClientImportNote::Unparsable {
                            file: profile.name.clone(),
                            error,
                        });
                        plan.notes.push(ClientImportNote::LocalProfileSkipped {
                            name: profile.name.clone(),
                        });
                        continue;
                    }
                },
            }
        }

        // 2. Deduplicate profiles within the same source client (same remote URL or identical
        //    local YAML body).
        match &profile.source {
            ProfileSource::Remote { url, .. } => {
                let key = url.trim().to_owned();
                if !seen_urls.insert(key.clone()) {
                    if profile.current && !kept.iter().any(|p| p.current)
                        && let Some(prev) = kept.iter_mut().find(|p| {
                            matches!(&p.source, ProfileSource::Remote { url: u, .. } if u.trim() == key)
                        })
                    {
                        prev.current = true;
                    }
                    plan.notes.push(ClientImportNote::ProfileAlreadyPresent {
                        name: profile.name.clone(),
                    });
                    continue;
                }
            }
            ProfileSource::Local => {
                if let Some(raw) = profile.yaml.as_deref() {
                    let key = raw.trim().to_owned();
                    if !seen_local_yaml.insert(key.clone()) {
                        if profile.current
                            && !kept.iter().any(|p| p.current)
                            && let Some(prev) = kept.iter_mut().find(|p| {
                                matches!(p.source, ProfileSource::Local)
                                    && p.yaml.as_deref().map(str::trim) == Some(key.as_str())
                            })
                        {
                            prev.current = true;
                        }
                        plan.notes.push(ClientImportNote::ProfileAlreadyPresent {
                            name: profile.name.clone(),
                        });
                        continue;
                    }
                }
            }
        }

        // 3. Emit a note when an imported profile references local file-based providers.
        if let Some(map) = parsed_mapping.as_ref() {
            let local_providers = find_local_file_providers(map);
            if !local_providers.is_empty() {
                let already_noted = plan.notes.iter().any(|n| {
                    matches!(
                        n,
                        ClientImportNote::PartialMapping { detail }
                            if detail.contains("file providers") && detail.contains(&profile.name)
                    )
                });
                if !already_noted {
                    plan.notes.push(ClientImportNote::PartialMapping {
                        detail: format!(
                            "Profile `{}` references local file provider(s) [{}]; local provider files are not copied automatically",
                            profile.name,
                            local_providers.join(", ")
                        ),
                    });
                }
            }
        }

        kept.push(profile);
    }

    plan.profiles = kept;
}

fn validate_cached_profile_yaml(raw: &str) -> Result<serde_yaml_ng::Mapping, String> {
    crate::subscription::validate_profile_yaml(raw).map_err(|err| err.to_string())?;
    match serde_yaml_ng::from_str::<Value>(raw) {
        Ok(Value::Mapping(map)) => Ok(map),
        Ok(_) => Err("cached profile YAML root must be a mapping".into()),
        Err(err) => Err(err.to_string()),
    }
}

fn find_local_file_providers(doc: &serde_yaml_ng::Mapping) -> Vec<String> {
    let mut found = Vec::new();
    for section in ["proxy-providers", "rule-providers"] {
        let Some(providers) = doc.get(section).and_then(Value::as_mapping) else {
            continue;
        };
        for (name_val, cfg_val) in providers {
            let Some(cfg) = cfg_val.as_mapping() else {
                continue;
            };
            let kind = cfg.get("type").and_then(Value::as_str).map(str::trim);
            let has_path = cfg
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.trim().is_empty());
            let has_url = cfg
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.trim().is_empty());
            let is_local_file = kind.is_some_and(|k| k.eq_ignore_ascii_case("file"))
                || (kind.is_none() && has_path && !has_url);
            if is_local_file && let Some(name) = name_val.as_str() {
                found.push(format!("{section}.{name}"));
            }
        }
    }
    found
}

// -------------------------------------------------------------------------------------------
// Platform base directory & detection helpers

fn looks_like_dir_direct(client: ImportClient, dir: &Path) -> bool {
    match client {
        ImportClient::ClashVergeRev => {
            dir.join("verge.yaml").is_file()
                || dir.join("profiles.yaml").is_file()
                || (dir.join("PORTABLE").exists()
                    && (dir.join("config.yaml").is_file() || dir.join("profiles").is_dir()))
        }
        ImportClient::ClashVerge => {
            dir.join("verge.yaml").is_file() || dir.join("profiles.yaml").is_file()
        }
        ImportClient::ClashParty | ImportClient::Sparkle => {
            dir.join("mihomo.yaml").is_file() || dir.join("profile.yaml").is_file()
        }
        ImportClient::ClashNyanpasu => {
            dir.join("nyanpasu-config.yaml").is_file()
                || dir.join("application.yaml").is_file()
                || dir.join("clash-config.yaml").is_file()
                || dir.join("profiles.yaml").is_file()
        }
        ImportClient::FlClash => {
            has_flclash_shared_prefs(&dir.join("shared_preferences.json"))
                || dir.join("config.json").is_file()
                || (dir.join("database.sqlite").is_file() && dir.join("profiles").is_dir())
        }
        ImportClient::ClashForWindows => {
            dir.join("cfw-settings.yaml").is_file()
                || dir.join("profiles").join("list.yml").is_file()
                || ((dir.join("config.yaml").is_file() || dir.join("config.yml").is_file())
                    && dir.join("profiles").is_dir())
        }
        ImportClient::ClashMi => {
            dir.join("profiles.json").is_file()
                || dir.join("setting.json").is_file()
                || dir.join("service_core_setting.json").is_file()
        }
        ImportClient::GuiForClash => {
            dir.join("user.yaml").is_file()
                || dir.join("profiles.yaml").is_file()
                || dir.join("subscribes.yaml").is_file()
        }
    }
}

fn has_flclash_shared_prefs(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_PREFS_PROBE_BYTES {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.contains("\"flutter.config\"") || text.contains("\"flutter.clash_config\"")
}

fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

fn roaming_data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".local").join("share")))
    }
}

fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".config")))
    }
}

fn local_cache_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library").join("Caches"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".cache")))
    }
}

/// Reads Clash Nyanpasu v2's `storage-location.yaml` relocation pointer, if present.
fn read_nyanpasu_storage_location(config_dir: &Path) -> Vec<PathBuf> {
    let path = config_dir.join("storage-location.yaml");
    let Ok(meta) = std::fs::metadata(&path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_LOCATION_FILE_BYTES {
        return Vec::new();
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(value) = serde_yaml_ng::from_str::<Value>(&raw) else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut add = |raw_path: &str| {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return;
        }
        let pb = PathBuf::from(trimmed);
        if seen.insert(pb.clone()) {
            out.push(pb.clone());
        }
        let nested = pb.join("config");
        if seen.insert(nested.clone()) {
            out.push(nested);
        }
    };

    match &value {
        Value::String(s) => add(s),
        Value::Mapping(map) => {
            for key in ["config_dir", "config", "app_dir", "path", "location"] {
                if let Some(s) = map.get(key).and_then(Value::as_str) {
                    add(s);
                }
            }
        }
        _ => {}
    }
    out
}

/// Probes `HKCU\Software\Clash Nyanpasu` value `AppDir` on Windows for custom data locations.
#[cfg(windows)]
fn read_nyanpasu_registry_app_dir() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };

    const MAX_REG_BYTES: u32 = 65_536;
    let subkey: Vec<u16> = "Software\\Clash Nyanpasu\0".encode_utf16().collect();
    let value: Vec<u16> = "AppDir\0".encode_utf16().collect();
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;

    let mut byte_len: u32 = 0;
    // SAFETY: `subkey` and `value` are NUL-terminated UTF-16 strings; `pvData` is null to query
    // the required buffer size without writing beyond `byte_len`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS || byte_len == 0 || byte_len > MAX_REG_BYTES {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: `buf` has capacity `>= byte_len` bytes and receives a UTF-16 string from Windows.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            flags,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let u16_len = (byte_len as usize / 2).min(buf.len());
    let slice = &buf[..u16_len];
    let trimmed = match slice.iter().position(|&c| c == 0) {
        Some(nul) => &slice[..nul],
        None => slice,
    };
    let path_str = OsString::from_wide(trimmed);
    if path_str.is_empty() {
        return None;
    }
    Some(PathBuf::from(path_str))
}

#[cfg(not(windows))]
fn read_nyanpasu_registry_app_dir() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_metadata_order_ids_and_zip_support() {
        let ids: Vec<&str> = ImportClient::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(
            ids,
            [
                "clash-verge-rev",
                "clash-party",
                "sparkle",
                "clash-nyanpasu",
                "clash-verge",
                "flclash",
                "clash-for-windows",
                "clash-mi",
                "gui-for-clash",
            ]
        );
        for client in ImportClient::ALL {
            assert!(!client.display_name().is_empty());
            assert!(!client.default_path_hint().is_empty());
            assert_eq!(
                client.accepts_zip_archive(),
                matches!(client, ImportClient::FlClash | ImportClient::ClashMi)
            );
        }
    }

    #[test]
    fn directory_detection_covers_direct_and_portable_layouts() {
        // Clash Party portable `<exe>/data`
        let party = tempfile::tempdir().unwrap();
        let party_data = party.path().join("data");
        std::fs::create_dir_all(&party_data).unwrap();
        std::fs::write(party_data.join("mihomo.yaml"), "mixed-port: 7890\n").unwrap();
        assert!(ImportClient::ClashParty.looks_like_dir(party.path()));
        assert_eq!(
            ImportClient::ClashParty.resolve_data_dir(party.path()),
            Some(party_data)
        );

        // Clash Mi nested `<dir>/clashmi`
        let mi = tempfile::tempdir().unwrap();
        let mi_inner = mi.path().join("clashmi");
        std::fs::create_dir_all(&mi_inner).unwrap();
        std::fs::write(mi_inner.join("profiles.json"), "{}").unwrap();
        assert!(ImportClient::ClashMi.looks_like_dir(mi.path()));
        assert_eq!(
            ImportClient::ClashMi.resolve_data_dir(mi.path()),
            Some(mi_inner)
        );

        // GUI.for.Clash portable `<dir>/data`
        let gfc = tempfile::tempdir().unwrap();
        let gfc_data = gfc.path().join("data");
        std::fs::create_dir_all(&gfc_data).unwrap();
        std::fs::write(gfc_data.join("user.yaml"), "lang: en\n").unwrap();
        assert!(ImportClient::GuiForClash.looks_like_dir(gfc.path()));
        assert_eq!(
            ImportClient::GuiForClash.resolve_data_dir(gfc.path()),
            Some(gfc_data)
        );

        // FlClash live `shared_preferences.json` requires `flutter.config`
        let fl = tempfile::tempdir().unwrap();
        std::fs::write(fl.path().join("shared_preferences.json"), "{\"other\":1}").unwrap();
        assert!(!ImportClient::FlClash.looks_like_dir(fl.path()));
        std::fs::write(
            fl.path().join("shared_preferences.json"),
            "{\"flutter.config\":\"{}\"}",
        )
        .unwrap();
        assert!(ImportClient::FlClash.looks_like_dir(fl.path()));

        // Nyanpasu v1 & v2
        let nyan = tempfile::tempdir().unwrap();
        let nyan_cfg = nyan.path().join("config");
        std::fs::create_dir_all(&nyan_cfg).unwrap();
        std::fs::write(nyan_cfg.join("application.yaml"), "language: en\n").unwrap();
        assert!(ImportClient::ClashNyanpasu.looks_like_dir(nyan.path()));
        assert_eq!(
            ImportClient::ClashNyanpasu.resolve_data_dir(nyan.path()),
            Some(nyan_cfg)
        );

        // CFW portable `<dir>/data`
        let cfw = tempfile::tempdir().unwrap();
        let cfw_data = cfw.path().join("data");
        std::fs::create_dir_all(&cfw_data).unwrap();
        std::fs::write(cfw_data.join("cfw-settings.yaml"), "language: 1\n").unwrap();
        assert!(ImportClient::ClashForWindows.looks_like_dir(cfw.path()));
        assert_eq!(
            ImportClient::ClashForWindows.resolve_data_dir(cfw.path()),
            Some(cfw_data)
        );
    }

    #[test]
    fn nyanpasu_storage_location_yaml_parses_custom_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("storage-location.yaml"),
            "config_dir: D:\\CustomNyanpasu\n",
        )
        .unwrap();
        let paths = read_nyanpasu_storage_location(dir.path());
        assert!(paths.contains(&PathBuf::from("D:\\CustomNyanpasu")));
        assert!(paths.contains(&PathBuf::from("D:\\CustomNyanpasu").join("config")));
    }
}
