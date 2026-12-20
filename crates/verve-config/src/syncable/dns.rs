use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::{sanitize_url_credentials_and_query, sanitize_yaml_secrets};

use super::clean_string_list;

/// Default Fake-IP IPv4 CIDR range injected by curated DNS and TUN modes.
pub const DEFAULT_FAKE_IP_RANGE: &str = "198.18.0.1/16";

/// Default Fake-IP IPv6 CIDR range injected when IPv6 is enabled alongside Fake-IP DNS.
pub const DEFAULT_FAKE_IP_RANGE6: &str = "2001:2::0/64";

/// Default DNS servers used to resolve proxy node hostnames without looping through proxy rules.
pub const DEFAULT_PROXY_SERVER_NAMESERVERS: &[&str] =
    &["tls://223.5.5.5:853", "https://doh.pub/dns-query"];

/// Default domain exemptions for Mihomo `sniffer.skip-domain` (Mijia IoT, Apple Push, Oray/Sunlogin).
pub const DEFAULT_SNIFFER_SKIP_DOMAINS: &[&str] = &[
    "Mijia Cloud",
    "dlg.io.mi.com",
    "+.push.apple.com",
    "+.oray.com",
    "+.sunlogin.net",
];

/// Domain sniffing injection policy (`auto`, `on`, or `off`).
///
/// - `Auto` (default): injects a safe default `sniffer` block only when neither the profile nor
///   overrides declare a `sniffer` mapping, leaving `sniffer.enable` unlocked for overrides.
/// - `On`: forces `sniffer.enable = true`, fills missing default sub-keys, and locks `sniffer.enable`.
/// - `Off`: forces `sniffer.enable = false` and locks `sniffer.enable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnifferMode {
    /// Fill safe default `sniffer` only when absent from profile/overrides.
    #[default]
    Auto,
    /// Force `sniffer.enable = true` and fill missing default sub-keys.
    On,
    /// Force `sniffer.enable = false`.
    Off,
}

impl SnifferMode {
    /// Returns the canonical lowercase string representation (`"auto"`, `"on"`, or `"off"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Parses a case-insensitive sniffer mode token (`"auto"`, `"on"`, or `"off"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

impl std::fmt::Display for SnifferMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Default Fake-IP filter list preserving LAN/mDNS, Windows NCSI connectivity probes, NTP, and STUN.
pub const DEFAULT_FAKE_IP_FILTERS: &[&str] = &[
    "*.lan",
    "*.local",
    "localhost.ptlogin2.qq.com",
    "dns.msftncsi.com",
    "www.msftconnecttest.com",
    "+.msftconnecttest.com",
    "+.msftncsi.com",
    "time.*.com",
    "ntp.*.com",
    "+.pool.ntp.org",
    "+.stun.*.*",
    "+.stun.*.*.*",
];

/// Default curated DNS override YAML template used when switching to raw YAML mode.
pub const DEFAULT_DNS_RAW_YAML: &str = "\
enable: true
use-hosts: true
use-system-hosts: true
respect-rules: false
enhanced-mode: fake-ip
fake-ip-range: 198.18.0.1/16
fake-ip-filter:
  - \"*.lan\"
  - \"*.local\"
  - localhost.ptlogin2.qq.com
  - dns.msftncsi.com
  - www.msftconnecttest.com
  - \"+.msftconnecttest.com\"
  - \"+.msftncsi.com\"
  - \"time.*.com\"
  - \"ntp.*.com\"
  - \"+.pool.ntp.org\"
  - \"+.stun.*.*\"
  - \"+.stun.*.*.*\"
default-nameserver:
  - system
  - 223.5.5.5
  - 119.29.29.29
proxy-server-nameserver:
  - tls://223.5.5.5:853
  - https://doh.pub/dns-query
nameserver:
  - tls://223.5.5.5:853
  - https://doh.pub/dns-query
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
    /// Whether Mihomo TLS/HTTP/QUIC domain sniffing (`sniffer`) is injected when compiled.
    pub sniffer_enabled: bool,
    /// Whether DNS upstream queries follow routing rules (`dns.respect-rules`, default `false`).
    pub respect_rules: bool,
    /// Optional override for `dns.fallback-filter.geoip` in curated form mode (`None` defaults to `true`).
    pub fallback_filter_geoip: Option<bool>,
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
            fake_ip_filter: DEFAULT_FAKE_IP_FILTERS
                .iter()
                .map(|entry| (*entry).to_owned())
                .collect(),
            default_nameserver: vec!["system".into(), "223.5.5.5".into(), "119.29.29.29".into()],
            nameserver: vec![
                "tls://223.5.5.5:853".into(),
                "https://doh.pub/dns-query".into(),
            ],
            direct_nameserver: Vec::new(),
            fallback: Vec::new(),
            hosts: BTreeMap::new(),
            raw_yaml: DEFAULT_DNS_RAW_YAML.into(),
            sniffer_enabled: false,
            respect_rules: false,
            fallback_filter_geoip: None,
        }
    }

    /// Returns the effective `fallback-filter.geoip` boolean (`true` when `None`).
    pub const fn effective_fallback_filter_geoip(&self) -> bool {
        match self.fallback_filter_geoip {
            Some(value) => value,
            None => true,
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
            validate_cidr("dns.fake_ip_range", &fake_ip_range)?;
            fake_ip_range
        };

        self.fake_ip_filter = clean_string_list(&self.fake_ip_filter);
        self.default_nameserver = clean_string_list(&self.default_nameserver);
        for entry in &self.default_nameserver {
            validate_default_nameserver(entry)?;
        }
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

fn validate_cidr(field: &'static str, raw: &str) -> Result<(), ConfigError> {
    let Some((ip_part, prefix_part)) = raw.split_once('/') else {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: "expected a valid CIDR range such as `198.18.0.1/16`".into(),
        });
    };
    let ip: IpAddr = ip_part.parse().map_err(|_| ConfigError::InvalidField {
        field,
        value: raw.to_owned(),
        reason: "CIDR network address is not a valid IP address".into(),
    })?;
    let max_prefix: u8 = if ip.is_ipv4() { 32 } else { 128 };
    let prefix: u8 = prefix_part.parse().map_err(|_| ConfigError::InvalidField {
        field,
        value: raw.to_owned(),
        reason: "CIDR prefix length must be a valid integer".into(),
    })?;
    if prefix > max_prefix {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: format!("CIDR prefix length must be between 0 and {max_prefix}"),
        });
    }
    Ok(())
}

/// Validates that a `default-nameserver` bootstrap entry uses a numeric IP address
/// (bare IP, `IP:port`, `[IPv6]:port`, `scheme://IP...`, `system`, or `dhcp://...`)
/// rather than a domain hostname that would cause a bootstrap resolution loop.
fn validate_default_nameserver(entry: &str) -> Result<(), ConfigError> {
    let without_tag = entry.split('#').next().unwrap_or(entry).trim();
    if without_tag.eq_ignore_ascii_case("system") {
        return Ok(());
    }
    if let Some(rest) = without_tag.strip_prefix("dhcp://") {
        if !rest.trim().is_empty() {
            return Ok(());
        }
        return Err(ConfigError::InvalidField {
            field: "dns.default_nameserver",
            value: entry.to_owned(),
            reason: "dhcp:// default-nameserver must specify an interface or `system`".into(),
        });
    }

    let host_port = if let Some((_, rest)) = without_tag.split_once("://") {
        let authority = rest.split(['/', '?']).next().unwrap_or(rest);
        match authority.rfind('@') {
            Some(idx) => &authority[idx + 1..],
            None => authority,
        }
    } else {
        without_tag
    };

    if host_port.parse::<IpAddr>().is_ok() || host_port.parse::<SocketAddr>().is_ok() {
        return Ok(());
    }
    if let Some(stripped) = host_port
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        && stripped.parse::<IpAddr>().is_ok()
    {
        return Ok(());
    }

    Err(ConfigError::InvalidField {
        field: "dns.default_nameserver",
        value: entry.to_owned(),
        reason: "default_nameserver entries must be IP or IP:port (domain hostnames are not allowed as bootstrap resolvers)".into(),
    })
}
