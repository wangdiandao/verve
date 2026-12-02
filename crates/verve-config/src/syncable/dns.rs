use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::{sanitize_url_credentials_and_query, sanitize_yaml_secrets};

use super::clean_string_list;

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

    /// Returns a diagnostic-safe copy with credentials/tokens scrubbed from DNS URLs and `raw_yaml`.
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.default_nameserver = copy
            .default_nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.nameserver = copy
            .nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.direct_nameserver = copy
            .direct_nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.fallback = copy
            .fallback
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.raw_yaml = sanitize_yaml_secrets(&copy.raw_yaml);
        copy
    }
}
