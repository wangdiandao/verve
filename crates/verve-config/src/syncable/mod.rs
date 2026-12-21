mod dns;
mod external_controller;
mod hotkeys;
mod tun;

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::{REDACTED_PLACEHOLDER, sanitize_url_credentials_and_query};
use crate::schema::{
    CURRENT_SYNCABLE_SCHEMA_VERSION, MigrationReport, SchemaDomain, parse_and_migrate_toml,
    validate_safe_file_name,
};

pub use dns::{
    DEFAULT_DNS_RAW_YAML, DEFAULT_FAKE_IP_FILTERS, DEFAULT_FAKE_IP_RANGE, DEFAULT_FAKE_IP_RANGE6,
    DEFAULT_PROXY_SERVER_NAMESERVERS, DEFAULT_SNIFFER_SKIP_DOMAINS, DnsConfig, SnifferMode,
};
pub use external_controller::{
    DEFAULT_EXTERNAL_CONTROLLER_ADDR, ExternalControllerConfig, GENERATED_CONTROLLER_SECRET_LEN,
    MIN_EXTERNAL_CONTROLLER_SECRET_LEN, generate_controller_secret,
};
pub use hotkeys::{HotkeysConfig, normalize_hotkey_shortcut};
pub use tun::{
    DEFAULT_TUN_DNS_HIJACK, DEFAULT_TUN_MTU, MIN_TUN_MTU, TunConfig, validate_tun_interface_name,
};

/// Origin metadata for an imported or local proxy profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileSource {
    /// Profile authored or imported locally from a file.
    Local,
    /// Remote subscription URL with optional periodic refresh interval and HTTP options.
    Remote {
        /// Subscription source URL.
        url: String,
        /// Automatic update interval in minutes, if enabled.
        #[serde(default)]
        update_interval_mins: Option<u32>,
        /// Whether subscription requests should route through the local Verve proxy.
        #[serde(default)]
        use_proxy: bool,
        /// Optional custom HTTP `User-Agent` header for subscription fetches.
        #[serde(default)]
        user_agent: Option<String>,
        /// Optional custom HTTP timeout in seconds (`1..=300`) for subscription fetches.
        #[serde(default)]
        timeout_secs: Option<u64>,
        /// Whether TLS certificate verification errors should be ignored for this subscription.
        #[serde(default)]
        accept_invalid_certs: bool,
    },
}

/// Registered profile entry stored in [`SyncableConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileEntry {
    /// Stable unique profile identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Local or remote origin details.
    pub source: ProfileSource,
    /// Relative YAML file name inside `profiles/`.
    pub file_name: String,
    /// Optional per-profile declarative Merge YAML file name inside `overrides/`.
    #[serde(default)]
    pub merge_file_name: Option<String>,
    /// Optional per-profile JS script file name inside `overrides/`.
    #[serde(default)]
    pub script_file_name: Option<String>,
}

/// Default probe URL used for proxy latency measurements.
pub const DEFAULT_DELAY_TEST_URL: &str = "http://cp.cloudflare.com/generate_204";

/// Default timeout in milliseconds used for proxy latency probes.
pub const DEFAULT_DELAY_TEST_TIMEOUT_MS: u64 = 10_000;

/// Minimum permitted delay test timeout in milliseconds.
pub const MIN_DELAY_TEST_TIMEOUT_MS: u64 = 500;

/// Maximum permitted delay test timeout in milliseconds.
pub const MAX_DELAY_TEST_TIMEOUT_MS: u64 = 30_000;

/// Default number of days to retain rotated application log files (`0` disables cleanup).
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 7;

/// Maximum permitted log retention period in days.
pub const MAX_LOG_RETENTION_DAYS: u32 = 365;

/// Default system proxy guard verification interval in seconds.
pub const DEFAULT_SYSPROXY_GUARD_INTERVAL_SECS: u64 = 30;

/// Minimum permitted system proxy guard interval in seconds.
pub const MIN_SYSPROXY_GUARD_INTERVAL_SECS: u64 = 5;

/// Maximum permitted system proxy guard interval in seconds.
pub const MAX_SYSPROXY_GUARD_INTERVAL_SECS: u64 = 3_600;

/// Minimum permitted remote subscription HTTP timeout in seconds.
pub const MIN_SUBSCRIPTION_TIMEOUT_SECS: u64 = 1;

/// Maximum permitted remote subscription HTTP timeout in seconds.
pub const MAX_SUBSCRIPTION_TIMEOUT_SECS: u64 = 300;

/// Default Mihomo `find-process-mode` (`"strict"`).
pub const DEFAULT_FIND_PROCESS_MODE: &str = "strict";

/// Default automatic GeoData update check interval in days (`7` days).
pub const DEFAULT_GEO_AUTO_UPDATE_INTERVAL_DAYS: u32 = 7;

/// Allowed automatic GeoData update check intervals in days (`0` = disabled).
pub const ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS: [u32; 5] = [0, 3, 7, 14, 30];

fn default_find_process_mode() -> String {
    DEFAULT_FIND_PROCESS_MODE.to_owned()
}

const fn default_geo_auto_update_interval_days() -> u32 {
    DEFAULT_GEO_AUTO_UPDATE_INTERVAL_DAYS
}

pub(crate) fn clean_string_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// Syncable configuration domain persisted to `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncableConfig {
    /// Configuration schema version for deterministic forward migrations.
    pub schema_version: u32,
    /// Active routing mode (`"rule"`, `"global"`, or `"direct"`).
    pub proxy_mode: String,
    /// Combined HTTP/SOCKS5 listening port (`mixed-port`).
    pub mixed_port: u16,
    /// Whether inbound proxy connections from LAN hosts are accepted.
    pub allow_lan: bool,
    /// Whether IPv6 resolution and forwarding are enabled.
    pub ipv6: bool,
    /// Kernel log severity (`"debug"`, `"info"`, `"warning"`, or `"error"`).
    pub log_level: String,
    /// Whether OS system proxy settings should be managed by Verve.
    pub system_proxy_enabled: bool,
    /// Host/CIDR patterns bypassed by the OS system proxy.
    pub system_proxy_bypass: Vec<String>,
    /// Whether OS-specific default local/private bypass rules are merged into system proxy bypass.
    pub use_default_bypass: bool,
    /// Whether the periodic System Proxy Guard re-applies proxy settings if overwritten externally.
    pub sysproxy_guard_enabled: bool,
    /// Verification interval in seconds for the System Proxy Guard (`5..=3600`, default `30`).
    pub sysproxy_guard_interval_secs: u64,
    /// Whether enabling TUN mode automatically turns off the OS system proxy to avoid double-proxying.
    pub auto_disable_sysproxy_on_tun: bool,
    /// Whether TUN virtual interface traffic capture is enabled.
    pub tun_enabled: bool,
    /// Detailed TUN interface configuration injected when `tun_enabled` is `true`.
    pub tun: TunConfig,
    /// Identifier of the currently selected active profile, if any.
    pub active_profile_id: Option<String>,
    /// Registered user profiles (stored in display order).
    pub profiles: Vec<ProfileEntry>,
    /// Optional provider homepage URLs keyed by profile ID (populated from `profile-web-page-url`).
    pub profile_web_page_urls: BTreeMap<String, String>,
    /// Whether global declarative Merge (`overrides/global.merge.yaml`) is enabled.
    pub global_merge_enabled: bool,
    /// Whether global JS override script (`overrides/global.script.js`) is enabled.
    pub global_script_enabled: bool,
    /// Declarative quick rules prepended ahead of profile rules.
    pub quick_rules: Vec<String>,
    /// UI color theme preference (`"system"`, `"light"`, or `"dark"`).
    pub theme_mode: String,
    /// Optional Material 3 dynamic-color seed color encoded as ARGB (`0xFFRRGGBB`).
    pub theme_seed_color: Option<u32>,
    /// Preferred UI locale tag (for example `"zh-CN"` or `"en-US"`).
    pub locale: String,
    /// Default HTTP URL used for proxy latency probes.
    pub default_delay_test_url: String,
    /// Default timeout in milliseconds used for proxy latency probes (`500..=30000`).
    pub default_delay_test_timeout_ms: u64,
    /// Whether Mihomo unified delay measurement (`unified-delay`) is enabled.
    pub unified_delay: bool,
    /// Whether Mihomo concurrent TCP dialing (`tcp-concurrent`) is enabled.
    pub tcp_concurrent: bool,
    /// Three-state domain sniffing policy (`auto`, `on`, or `off`).
    ///
    /// When `None` (legacy `v1` `settings.toml` without `sniffer_mode`), [`Self::effective_sniffer_mode`]
    /// derives `On` if `dns.sniffer_enabled` is `true` and `Auto` otherwise. Saving an explicit
    /// `sniffer_mode` mirrors `dns.sniffer_enabled = (mode == SnifferMode::On)` for safe downgrades.
    #[serde(default)]
    pub sniffer_mode: Option<SnifferMode>,
    /// Mihomo `find-process-mode` (`"strict"` by default, `"always"`, or `"off"`).
    #[serde(default = "default_find_process_mode")]
    pub find_process_mode: String,
    /// Automatic GeoData update check interval in days (`0` = off, `3`, `7` by default, `14`, or `30`).
    #[serde(default = "default_geo_auto_update_interval_days")]
    pub geo_auto_update_interval_days: u32,
    /// Whether active connections are automatically closed when switching proxy nodes.
    pub auto_close_connections: bool,
    /// DNS override configuration (curated form or raw YAML dual-mode).
    pub dns: DnsConfig,
    /// Number of days to retain rotated application log files (`0` disables auto-cleanup).
    pub log_retention_days: u32,
    /// Optional global desktop hotkey bindings (all unbound and disabled by default).
    pub hotkeys: HotkeysConfig,
    /// Opt-in Mihomo external TCP controller configuration (disabled by default).
    pub external_controller: ExternalControllerConfig,
    /// Whether exiting from the system tray or menu prompts for confirmation.
    pub confirm_on_exit: bool,
}

impl Default for SyncableConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SYNCABLE_SCHEMA_VERSION,
            proxy_mode: "rule".into(),
            mixed_port: 7897,
            allow_lan: false,
            ipv6: false,
            log_level: "info".into(),
            system_proxy_enabled: false,
            system_proxy_bypass: Vec::new(),
            use_default_bypass: true,
            sysproxy_guard_enabled: true,
            sysproxy_guard_interval_secs: DEFAULT_SYSPROXY_GUARD_INTERVAL_SECS,
            auto_disable_sysproxy_on_tun: true,
            tun_enabled: false,
            tun: TunConfig::default(),
            active_profile_id: None,
            profiles: Vec::new(),
            profile_web_page_urls: BTreeMap::new(),
            global_merge_enabled: false,
            global_script_enabled: false,
            quick_rules: Vec::new(),
            theme_mode: "system".into(),
            theme_seed_color: None,
            locale: "zh-CN".into(),
            default_delay_test_url: DEFAULT_DELAY_TEST_URL.into(),
            default_delay_test_timeout_ms: DEFAULT_DELAY_TEST_TIMEOUT_MS,
            unified_delay: true,
            tcp_concurrent: true,
            sniffer_mode: None,
            find_process_mode: default_find_process_mode(),
            geo_auto_update_interval_days: default_geo_auto_update_interval_days(),
            auto_close_connections: true,
            dns: DnsConfig::default(),
            log_retention_days: DEFAULT_LOG_RETENTION_DAYS,
            hotkeys: HotkeysConfig::default(),
            external_controller: ExternalControllerConfig::default(),
            confirm_on_exit: false,
        }
    }
}

impl SyncableConfig {
    /// Parses `settings.toml`, migrating older schema versions forward if necessary.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let (config, _report) = Self::from_toml_str_with_report(raw)?;
        Ok(config)
    }

    /// Parses `settings.toml`, migrating older schema versions forward step-by-step and
    /// returning both the validated configuration and its [`MigrationReport`].
    pub fn from_toml_str_with_report(raw: &str) -> Result<(Self, MigrationReport), ConfigError> {
        let (mut config, report): (Self, MigrationReport) = parse_and_migrate_toml(
            SchemaDomain::Syncable,
            raw,
            CURRENT_SYNCABLE_SCHEMA_VERSION,
            migrate_syncable_step,
        )?;
        config.normalize_and_validate()?;
        Ok((config, report))
    }

    /// Validates and serializes this configuration into a TOML string.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize_and_validate()?;
        Ok(toml::to_string_pretty(&normalized)?)
    }

    /// Returns the effective domain sniffer policy (`auto`, `on`, or `off`).
    ///
    /// When `sniffer_mode` is unset (for example on a legacy `v1` `settings.toml` written before
    /// `sniffer_mode` existed), maps `dns.sniffer_enabled == true` to [`SnifferMode::On`] and
    /// `false` to [`SnifferMode::Auto`].
    #[must_use]
    pub const fn effective_sniffer_mode(&self) -> SnifferMode {
        match self.sniffer_mode {
            Some(mode) => mode,
            None if self.dns.sniffer_enabled => SnifferMode::On,
            None => SnifferMode::Auto,
        }
    }

    /// Sets `sniffer_mode` and mirrors `dns.sniffer_enabled = (mode == SnifferMode::On)` so
    /// downgrading to an older Verve version preserves explicit `on` vs non-forced intent.
    pub fn set_sniffer_mode(&mut self, mode: SnifferMode) {
        self.sniffer_mode = Some(mode);
        self.dns.sniffer_enabled = mode == SnifferMode::On;
    }

    /// Returns the provider homepage URL associated with `profile_id`, if recorded.
    pub fn profile_web_page_url(&self, profile_id: &str) -> Option<&str> {
        self.profile_web_page_urls
            .get(profile_id)
            .map(String::as_str)
    }

    /// Sets or clears the provider homepage URL associated with `profile_id`.
    pub fn set_profile_web_page_url(&mut self, profile_id: impl Into<String>, url: Option<String>) {
        let id = profile_id.into();
        match url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty()) {
            Some(clean) => {
                self.profile_web_page_urls.insert(id, clean);
            }
            None => {
                self.profile_web_page_urls.remove(&id);
            }
        }
    }

    /// Reorders `self.profiles` in place to match `ordered_ids`.
    ///
    /// `ordered_ids` must be an exact permutation of existing profile identifiers (no duplicates,
    /// no unknown identifiers, and no missing identifiers).
    pub fn reorder_profiles(&mut self, ordered_ids: &[String]) -> Result<(), ConfigError> {
        let mut seen = HashSet::with_capacity(ordered_ids.len());
        for id in ordered_ids {
            if !seen.insert(id.as_str()) {
                return Err(ConfigError::InvalidField {
                    field: "ordered_ids",
                    value: id.clone(),
                    reason: "ordered_ids contains duplicate profile identifiers".into(),
                });
            }
        }

        let existing: HashSet<&str> = self.profiles.iter().map(|p| p.id.as_str()).collect();
        for id in ordered_ids {
            if !existing.contains(id.as_str()) {
                return Err(ConfigError::InvalidField {
                    field: "ordered_ids",
                    value: id.clone(),
                    reason: "ordered_ids references an unknown profile identifier".into(),
                });
            }
        }

        if ordered_ids.len() != self.profiles.len() {
            return Err(ConfigError::InvalidField {
                field: "ordered_ids",
                value: format!("{} of {} profiles", ordered_ids.len(), self.profiles.len()),
                reason: "ordered_ids must include every existing profile identifier exactly once"
                    .into(),
            });
        }

        let mut by_id: HashMap<String, ProfileEntry> = self
            .profiles
            .drain(..)
            .map(|entry| (entry.id.clone(), entry))
            .collect();
        for id in ordered_ids {
            if let Some(entry) = by_id.remove(id) {
                self.profiles.push(entry);
            }
        }
        Ok(())
    }

    /// Returns a diagnostic-safe copy of this configuration with secrets, tokens, and
    /// subscription URLs replaced by [`REDACTED_PLACEHOLDER`].
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.external_controller = self.external_controller.sanitized();
        copy.dns = self.dns.sanitized();
        copy.default_delay_test_url =
            sanitize_url_credentials_and_query(&self.default_delay_test_url);
        for profile in &mut copy.profiles {
            if let ProfileSource::Remote { url, .. } = &mut profile.source
                && !url.is_empty()
            {
                *url = REDACTED_PLACEHOLDER.to_owned();
            }
        }
        for url in copy.profile_web_page_urls.values_mut() {
            *url = sanitize_url_credentials_and_query(url);
        }
        copy
    }

    /// Serializes a redacted diagnostic TOML representation of this configuration without
    /// leaking controller secrets, subscription URLs, or DNS credentials.
    pub fn to_sanitized_toml_string(&self) -> Result<String, ConfigError> {
        let sanitized = self.sanitized();
        Ok(toml::to_string_pretty(&sanitized)?)
    }

    /// Normalizes canonical string fields and validates invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.schema_version = CURRENT_SYNCABLE_SCHEMA_VERSION;
        self.proxy_mode = normalize_proxy_mode(&self.proxy_mode)?;
        if self.mixed_port == 0 {
            return Err(ConfigError::InvalidField {
                field: "mixed_port",
                value: "0".into(),
                reason: "mixed_port must be greater than 0".into(),
            });
        }
        self.log_level = normalize_log_level(&self.log_level)?;
        if !(MIN_SYSPROXY_GUARD_INTERVAL_SECS..=MAX_SYSPROXY_GUARD_INTERVAL_SECS)
            .contains(&self.sysproxy_guard_interval_secs)
        {
            return Err(ConfigError::InvalidField {
                field: "sysproxy_guard_interval_secs",
                value: self.sysproxy_guard_interval_secs.to_string(),
                reason: format!(
                    "sysproxy_guard_interval_secs must be between {MIN_SYSPROXY_GUARD_INTERVAL_SECS} and {MAX_SYSPROXY_GUARD_INTERVAL_SECS} seconds"
                ),
            });
        }
        self.tun.normalize_and_validate()?;
        self.theme_mode = normalize_theme_mode(&self.theme_mode)?;
        self.locale = normalize_locale(&self.locale)?;
        let delay_url = self.default_delay_test_url.trim().to_owned();
        if delay_url.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "default_delay_test_url",
                value: self.default_delay_test_url.clone(),
                reason: "default_delay_test_url must not be empty".into(),
            });
        }
        self.default_delay_test_url = delay_url;
        if !(MIN_DELAY_TEST_TIMEOUT_MS..=MAX_DELAY_TEST_TIMEOUT_MS)
            .contains(&self.default_delay_test_timeout_ms)
        {
            return Err(ConfigError::InvalidField {
                field: "default_delay_test_timeout_ms",
                value: self.default_delay_test_timeout_ms.to_string(),
                reason: format!(
                    "timeout must be between {MIN_DELAY_TEST_TIMEOUT_MS} and {MAX_DELAY_TEST_TIMEOUT_MS} ms"
                ),
            });
        }
        self.dns.normalize_and_validate()?;
        if let Some(mode) = self.sniffer_mode {
            self.dns.sniffer_enabled = mode == SnifferMode::On;
        }
        self.find_process_mode = normalize_find_process_mode(&self.find_process_mode)?;
        self.geo_auto_update_interval_days =
            normalize_geo_auto_update_interval_days(self.geo_auto_update_interval_days)?;
        if self.log_retention_days > MAX_LOG_RETENTION_DAYS {
            return Err(ConfigError::InvalidField {
                field: "log_retention_days",
                value: self.log_retention_days.to_string(),
                reason: format!("log_retention_days must be at most {MAX_LOG_RETENTION_DAYS}"),
            });
        }
        self.hotkeys.normalize_and_validate()?;
        self.external_controller.normalize_and_validate()?;
        if self.external_controller.enabled
            && let Ok(addr) = self
                .external_controller
                .listen_addr
                .parse::<std::net::SocketAddr>()
            && addr.port() == self.mixed_port
        {
            return Err(ConfigError::InvalidField {
                field: "external_controller.listen_addr",
                value: self.external_controller.listen_addr.clone(),
                reason: format!(
                    "external controller port {} conflicts with mixed_port",
                    self.mixed_port
                ),
            });
        }

        let mut normalized_quick_rules = Vec::with_capacity(self.quick_rules.len());
        for raw_rule in &self.quick_rules {
            let trimmed = raw_rule.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    value: raw_rule.clone(),
                    reason: "quick rule must not be empty".into(),
                });
            }
            if trimmed.contains(['\r', '\n']) {
                return Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    value: raw_rule.clone(),
                    reason: "quick rule must be a single line".into(),
                });
            }
            let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
            if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
                return Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    value: raw_rule.clone(),
                    reason: "quick rule must contain at least 2 non-empty comma-separated parts"
                        .into(),
                });
            }
            let rule_type = parts[0].to_ascii_uppercase();
            if matches!(rule_type.as_str(), "MATCH" | "FINAL") {
                return Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    value: raw_rule.clone(),
                    reason: "MATCH/FINAL rules are not allowed in quick_rules because they short-circuit all subsequent rules".into(),
                });
            }
            let mut rebuilt = Vec::with_capacity(parts.len());
            rebuilt.push(rule_type);
            for part in &parts[1..] {
                rebuilt.push((*part).to_owned());
            }
            normalized_quick_rules.push(rebuilt.join(","));
        }
        self.quick_rules = normalized_quick_rules;

        let mut cleaned_web_urls = BTreeMap::new();
        for (id, raw_url) in &self.profile_web_page_urls {
            let trimmed_id = id.trim();
            let trimmed_url = raw_url.trim();
            if trimmed_id.is_empty() || trimmed_url.is_empty() {
                continue;
            }
            if !(trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://")) {
                return Err(ConfigError::InvalidField {
                    field: "profile_web_page_urls",
                    value: trimmed_url.to_owned(),
                    reason: "profile web page URL must start with http:// or https://".into(),
                });
            }
            cleaned_web_urls.insert(trimmed_id.to_owned(), trimmed_url.to_owned());
        }
        self.profile_web_page_urls = cleaned_web_urls;

        let mut seen_profile_ids = HashSet::with_capacity(self.profiles.len());
        let mut seen_profile_files = HashSet::with_capacity(self.profiles.len());
        for profile in &mut self.profiles {
            let trimmed_id = profile.id.trim();
            if trimmed_id.is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "profiles.id",
                    value: profile.id.clone(),
                    reason: "profile id must not be empty".into(),
                });
            }
            if !seen_profile_ids.insert(trimmed_id.to_owned()) {
                return Err(ConfigError::InvalidField {
                    field: "profiles.id",
                    value: profile.id.clone(),
                    reason: "duplicate profile id".into(),
                });
            }
            if profile.name.trim().is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "profiles.name",
                    value: profile.name.clone(),
                    reason: "profile name must not be empty".into(),
                });
            }
            validate_safe_file_name("profiles.file_name", &profile.file_name)?;
            if !seen_profile_files.insert(profile.file_name.to_ascii_lowercase()) {
                return Err(ConfigError::InvalidField {
                    field: "profiles.file_name",
                    value: profile.file_name.clone(),
                    reason: "duplicate profile file_name".into(),
                });
            }
            if let Some(merge_file) = &profile.merge_file_name {
                validate_safe_file_name("profiles.merge_file_name", merge_file)?;
            }
            if let Some(script_file) = &profile.script_file_name {
                validate_safe_file_name("profiles.script_file_name", script_file)?;
            }
            if let ProfileSource::Remote {
                url,
                user_agent,
                timeout_secs,
                ..
            } = &mut profile.source
            {
                if url.trim().is_empty() {
                    return Err(ConfigError::InvalidField {
                        field: "profiles.source.url",
                        value: url.clone(),
                        reason: "remote profile URL must not be empty".into(),
                    });
                }
                if let Some(ua) = user_agent.take() {
                    let trimmed = ua.trim();
                    if !trimmed.is_empty() {
                        *user_agent = Some(trimmed.to_owned());
                    }
                }
                if let Some(timeout) = *timeout_secs
                    && !(MIN_SUBSCRIPTION_TIMEOUT_SECS..=MAX_SUBSCRIPTION_TIMEOUT_SECS)
                        .contains(&timeout)
                {
                    return Err(ConfigError::InvalidField {
                        field: "profiles.source.timeout_secs",
                        value: timeout.to_string(),
                        reason: format!(
                            "timeout_secs must be between {MIN_SUBSCRIPTION_TIMEOUT_SECS} and {MAX_SUBSCRIPTION_TIMEOUT_SECS} seconds"
                        ),
                    });
                }
            }
        }

        Ok(())
    }
}

fn migrate_syncable_step(from_version: u32, _table: &mut toml::Table) -> Result<(), ConfigError> {
    match from_version {
        0 => {
            // v0 -> v1: missing fields fall back to SyncableConfig::default() during
            // deserialization, and `schema_version` is upgraded deterministically to 1.
            Ok(())
        }
        other => Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Syncable,
            found: other,
            max_supported: CURRENT_SYNCABLE_SCHEMA_VERSION,
        }),
    }
}

fn normalize_proxy_mode(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "rule" | "global" | "direct" => Ok(normalized),
        _ => Err(ConfigError::InvalidField {
            field: "proxy_mode",
            value: raw.to_owned(),
            reason: "expected one of \"rule\", \"global\", or \"direct\"".into(),
        }),
    }
}

fn normalize_log_level(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "debug" | "info" | "warning" | "error" => Ok(normalized),
        "warn" => Ok("warning".into()),
        _ => Err(ConfigError::InvalidField {
            field: "log_level",
            value: raw.to_owned(),
            reason: "expected one of \"debug\", \"info\", \"warning\", or \"error\"".into(),
        }),
    }
}

fn normalize_theme_mode(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "system" | "light" | "dark" => Ok(normalized),
        _ => Err(ConfigError::InvalidField {
            field: "theme_mode",
            value: raw.to_owned(),
            reason: "expected one of \"system\", \"light\", or \"dark\"".into(),
        }),
    }
}

/// Normalizes and validates Mihomo `find-process-mode` (`"strict"`, `"always"`, or `"off"`).
pub fn normalize_find_process_mode(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "strict" | "always" | "off" => Ok(normalized),
        _ => Err(ConfigError::InvalidField {
            field: "find_process_mode",
            value: raw.to_owned(),
            reason: "expected one of \"strict\", \"always\", or \"off\"".into(),
        }),
    }
}

/// Validates automatic GeoData update check interval in days (`0`, `3`, `7`, `14`, or `30`).
pub fn normalize_geo_auto_update_interval_days(days: u32) -> Result<u32, ConfigError> {
    if ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS.contains(&days) {
        Ok(days)
    } else {
        Err(ConfigError::InvalidField {
            field: "geo_auto_update_interval_days",
            value: days.to_string(),
            reason: "expected one of 0 (off), 3, 7, 14, or 30 days".into(),
        })
    }
}

/// Normalizes and validates a UI locale tag (`"zh-CN"` or `"en-US"`).
pub fn normalize_locale(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "zh" | "zh-cn" => Ok("zh-CN".to_owned()),
        "en" | "en-us" => Ok("en-US".to_owned()),
        _ => Err(ConfigError::InvalidField {
            field: "locale",
            value: raw.to_owned(),
            reason: "expected \"zh-CN\" or \"en-US\"".into(),
        }),
    }
}
