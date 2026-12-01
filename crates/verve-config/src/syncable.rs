use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::schema::{CURRENT_SCHEMA_VERSION, parse_and_migrate_toml, validate_safe_file_name};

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
pub const DEFAULT_DELAY_TEST_URL: &str = "http://www.gstatic.com/generate_204";

/// Default timeout in milliseconds used for proxy latency probes.
pub const DEFAULT_DELAY_TEST_TIMEOUT_MS: u64 = 5_000;

/// Minimum permitted delay test timeout in milliseconds.
pub const MIN_DELAY_TEST_TIMEOUT_MS: u64 = 500;

/// Maximum permitted delay test timeout in milliseconds.
pub const MAX_DELAY_TEST_TIMEOUT_MS: u64 = 30_000;

/// Default number of days to retain rotated application log files (`0` disables cleanup).
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 7;

/// Maximum permitted log retention period in days.
pub const MAX_LOG_RETENTION_DAYS: u32 = 365;

/// Default Fake-IP CIDR range injected by curated DNS override mode.
pub const DEFAULT_FAKE_IP_RANGE: &str = "198.18.0.1/16";

/// Default curated DNS override YAML template used when switching to raw YAML mode.
pub const DEFAULT_DNS_RAW_YAML: &str = "\
enable: true
enhanced-mode: fake-ip
fake-ip-range: 198.18.0.1/16
default-nameserver:
  - 223.5.5.5
  - 119.29.29.29
nameserver:
  - https://doh.pub/dns-query
  - https://dns.alidns.com/dns-query
fallback:
  - https://1.1.1.1/dns-query
  - https://dns.google/dns-query
";

/// Minimum permitted IPv6/TUN interface MTU.
const MIN_TUN_MTU: u16 = 1280;

/// DNS override configuration persisted in `settings.toml`.
///
/// Supports both a curated form mode (`mode = "form"`) and a raw YAML mode (`mode = "yaml"`)
/// injected by `verve-compiler` when `enabled` is `true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsConfig {
    /// Whether Verve injects a custom DNS override into compiled profiles.
    pub enabled: bool,
    /// Editor/injection mode: `"form"` (curated fields) or `"yaml"` (raw YAML mapping).
    pub mode: String,
    /// Mihomo DNS enhanced mode (`"fake-ip"` or `"redir-host"`).
    pub enhanced_mode: String,
    /// CIDR pool used for Fake-IP allocation (for example `"198.18.0.1/16"`).
    pub fake_ip_range: String,
    /// Domain patterns bypassing Fake-IP allocation.
    pub fake_ip_filter: Vec<String>,
    /// Bootstrap DNS servers used to resolve DoH/DoT nameserver hostnames.
    pub default_nameserver: Vec<String>,
    /// Primary DNS nameservers.
    pub nameserver: Vec<String>,
    /// Direct DNS nameservers used for direct outbound traffic (`direct-nameserver`).
    pub direct_nameserver: Vec<String>,
    /// Fallback DNS nameservers.
    pub fallback: Vec<String>,
    /// Static hostname-to-IP overrides injected into Mihomo `hosts`.
    pub hosts: BTreeMap<String, String>,
    /// Raw Mihomo `dns` YAML document used when `mode == "yaml"`.
    pub raw_yaml: String,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self::safe_defaults()
    }
}

impl DnsConfig {
    /// Returns curated safe default DNS settings (disabled by default until opted in).
    pub fn safe_defaults() -> Self {
        Self {
            enabled: false,
            mode: "form".into(),
            enhanced_mode: "fake-ip".into(),
            fake_ip_range: DEFAULT_FAKE_IP_RANGE.into(),
            fake_ip_filter: vec![
                "*.lan".into(),
                "*.local".into(),
                "localhost.ptlogin2.qq.com".into(),
            ],
            default_nameserver: vec!["223.5.5.5".into(), "119.29.29.29".into()],
            nameserver: vec![
                "https://doh.pub/dns-query".into(),
                "https://dns.alidns.com/dns-query".into(),
            ],
            direct_nameserver: Vec::new(),
            fallback: vec![
                "https://1.1.1.1/dns-query".into(),
                "https://dns.google/dns-query".into(),
            ],
            hosts: BTreeMap::new(),
            raw_yaml: DEFAULT_DNS_RAW_YAML.into(),
        }
    }

    /// Normalizes string/list fields and validates DNS configuration invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let mode = self.mode.trim().to_ascii_lowercase();
        match mode.as_str() {
            "form" | "yaml" => self.mode = mode,
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "dns.mode",
                    value: self.mode.clone(),
                    reason: "expected \"form\" or \"yaml\"".into(),
                });
            }
        }

        let enhanced = self.enhanced_mode.trim().to_ascii_lowercase();
        match enhanced.as_str() {
            "fake-ip" | "redir-host" => self.enhanced_mode = enhanced,
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "dns.enhanced_mode",
                    value: self.enhanced_mode.clone(),
                    reason: "expected \"fake-ip\" or \"redir-host\"".into(),
                });
            }
        }

        let fake_ip_range = self.fake_ip_range.trim().to_owned();
        self.fake_ip_range = if fake_ip_range.is_empty() {
            DEFAULT_FAKE_IP_RANGE.to_owned()
        } else {
            fake_ip_range
        };

        self.fake_ip_filter = clean_string_list(&self.fake_ip_filter);
        self.default_nameserver = clean_string_list(&self.default_nameserver);
        self.nameserver = clean_string_list(&self.nameserver);
        self.direct_nameserver = clean_string_list(&self.direct_nameserver);
        self.fallback = clean_string_list(&self.fallback);

        let mut cleaned_hosts = BTreeMap::new();
        for (host, value) in &self.hosts {
            let k = host.trim();
            let v = value.trim();
            if !k.is_empty() && !v.is_empty() {
                cleaned_hosts.insert(k.to_owned(), v.to_owned());
            }
        }
        self.hosts = cleaned_hosts;

        if self.enabled && self.mode == "yaml" && self.raw_yaml.trim().is_empty() {
            return Err(ConfigError::InvalidField {
                field: "dns.raw_yaml",
                value: String::new(),
                reason: "DNS raw YAML must not be empty when YAML mode is enabled".into(),
            });
        }

        Ok(())
    }
}

fn clean_string_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// TUN virtual interface configuration persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunConfig {
    /// Network stack (`"system"`, `"gvisor"`, or `"mixed"`).
    pub stack: String,
    /// Whether the kernel should automatically configure OS routing tables.
    pub auto_route: bool,
    /// Whether strict route enforcement is enabled.
    pub strict_route: bool,
    /// DNS hijack rules (for example `["any:53"]`).
    pub dns_hijack: Vec<String>,
    /// Virtual interface MTU (validated `>= 1280`).
    pub mtu: u16,
    /// CIDR address ranges excluded from TUN routing.
    pub route_exclude_address: Vec<String>,
}

impl Default for TunConfig {
    fn default() -> Self {
        Self {
            stack: "mixed".into(),
            auto_route: true,
            strict_route: true,
            dns_hijack: vec!["any:53".to_owned()],
            mtu: 9000,
            route_exclude_address: Vec::new(),
        }
    }
}

impl TunConfig {
    /// Returns the safe default TUN configuration (`stack = "mixed"`, `mtu = 9000`).
    pub fn safe_defaults() -> Self {
        Self::default()
    }

    /// Normalizes string/list fields and validates TUN invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let normalized_stack = self.stack.trim().to_ascii_lowercase();
        match normalized_stack.as_str() {
            "system" | "gvisor" | "mixed" => {
                self.stack = normalized_stack;
            }
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "tun.stack",
                    value: self.stack.clone(),
                    reason: "expected one of \"system\", \"gvisor\", or \"mixed\"".into(),
                });
            }
        }

        if self.mtu < MIN_TUN_MTU {
            return Err(ConfigError::InvalidField {
                field: "tun.mtu",
                value: self.mtu.to_string(),
                reason: format!("MTU must be at least {MIN_TUN_MTU}"),
            });
        }

        self.dns_hijack = self
            .dns_hijack
            .iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();

        self.route_exclude_address = self
            .route_exclude_address
            .iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();

        Ok(())
    }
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
    /// Whether TUN virtual interface traffic capture is enabled.
    pub tun_enabled: bool,
    /// Detailed TUN interface configuration injected when `tun_enabled` is `true`.
    pub tun: TunConfig,
    /// Identifier of the currently selected active profile, if any.
    pub active_profile_id: Option<String>,
    /// Registered user profiles.
    pub profiles: Vec<ProfileEntry>,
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
    /// Whether active connections are automatically closed when switching proxy nodes.
    pub auto_close_connections: bool,
    /// DNS override configuration (curated form or raw YAML dual-mode).
    pub dns: DnsConfig,
    /// Number of days to retain rotated application log files (`0` disables auto-cleanup).
    pub log_retention_days: u32,
}

impl Default for SyncableConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            proxy_mode: "rule".into(),
            mixed_port: 7897,
            allow_lan: false,
            ipv6: false,
            log_level: "info".into(),
            system_proxy_enabled: false,
            system_proxy_bypass: Vec::new(),
            tun_enabled: false,
            tun: TunConfig::default(),
            active_profile_id: None,
            profiles: Vec::new(),
            global_merge_enabled: false,
            global_script_enabled: false,
            quick_rules: Vec::new(),
            theme_mode: "system".into(),
            theme_seed_color: None,
            locale: "zh-CN".into(),
            default_delay_test_url: DEFAULT_DELAY_TEST_URL.into(),
            default_delay_test_timeout_ms: DEFAULT_DELAY_TEST_TIMEOUT_MS,
            unified_delay: false,
            auto_close_connections: false,
            dns: DnsConfig::default(),
            log_retention_days: DEFAULT_LOG_RETENTION_DAYS,
        }
    }
}

impl SyncableConfig {
    /// Parses `settings.toml`, migrating older schema versions forward if necessary.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let mut config: Self = parse_and_migrate_toml(raw, migrate_syncable_v0)?;
        config.normalize_and_validate()?;
        Ok(config)
    }

    /// Validates and serializes this configuration into a TOML string.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize_and_validate()?;
        Ok(toml::to_string_pretty(&normalized)?)
    }

    /// Normalizes canonical string fields and validates invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.schema_version = CURRENT_SCHEMA_VERSION;
        self.proxy_mode = normalize_proxy_mode(&self.proxy_mode)?;
        if self.mixed_port == 0 {
            return Err(ConfigError::InvalidField {
                field: "mixed_port",
                value: "0".into(),
                reason: "mixed_port must be greater than 0".into(),
            });
        }
        self.log_level = normalize_log_level(&self.log_level)?;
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
        if self.log_retention_days > MAX_LOG_RETENTION_DAYS {
            return Err(ConfigError::InvalidField {
                field: "log_retention_days",
                value: self.log_retention_days.to_string(),
                reason: format!("log_retention_days must be at most {MAX_LOG_RETENTION_DAYS}"),
            });
        }

        for profile in &mut self.profiles {
            if profile.id.trim().is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "profiles.id",
                    value: profile.id.clone(),
                    reason: "profile id must not be empty".into(),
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
                    && !(1..=300).contains(&timeout)
                {
                    return Err(ConfigError::InvalidField {
                        field: "profiles.source.timeout_secs",
                        value: timeout.to_string(),
                        reason: "timeout_secs must be between 1 and 300 seconds".into(),
                    });
                }
            }
        }

        Ok(())
    }
}

fn migrate_syncable_v0(_table: &mut toml::Table) -> Result<(), ConfigError> {
    // v0 -> v1: missing fields fall back to SyncableConfig::default() during deserialization,
    // and `schema_version` is upgraded deterministically to CURRENT_SCHEMA_VERSION.
    Ok(())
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
