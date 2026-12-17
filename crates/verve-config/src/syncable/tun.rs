use serde::{Deserialize, Serialize};

use crate::ConfigError;

use super::clean_string_list;

/// Minimum permitted IPv6/TUN interface MTU.
pub const MIN_TUN_MTU: u16 = 1280;

/// Default virtual TUN interface MTU (`1500` avoids fragmentation on PPPoE/VPN/Wintun links).
pub const DEFAULT_TUN_MTU: u16 = 1500;

/// Default TUN DNS hijack targets capturing both UDP and TCP DNS traffic.
pub const DEFAULT_TUN_DNS_HIJACK: &[&str] = &["any:53", "tcp://any:53"];

/// Maximum permitted length of a custom TUN network interface name on Unix (`IFNAMSIZ - 1`).
#[cfg(unix)]
const MAX_TUN_INTERFACE_NAME_LEN: usize = 15;

/// Maximum permitted length of a custom TUN network interface name on Windows (Wintun).
#[cfg(not(unix))]
const MAX_TUN_INTERFACE_NAME_LEN: usize = 64;

/// Validates a custom TUN network interface name (`tun.device` / `local.tun_interface_name`).
///
/// Rejects empty strings, whitespace, control characters, path/Windows-illegal punctuation,
/// and platform-exceeding lengths (15 bytes on Unix `IFNAMSIZ - 1`, 64 bytes on Windows).
pub fn validate_tun_interface_name(name: &str) -> Result<(), ConfigError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        return Err(ConfigError::InvalidField {
            field: "tun_interface_name",
            value: name.to_owned(),
            reason: "TUN interface name must be non-empty without surrounding whitespace".into(),
        });
    }
    if name.len() > MAX_TUN_INTERFACE_NAME_LEN {
        return Err(ConfigError::InvalidField {
            field: "tun_interface_name",
            value: name.to_owned(),
            reason: format!(
                "TUN interface name must be at most {MAX_TUN_INTERFACE_NAME_LEN} bytes on this platform"
            ),
        });
    }
    if name.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ';' | ','
            )
    }) {
        return Err(ConfigError::InvalidField {
            field: "tun_interface_name",
            value: name.to_owned(),
            reason: "TUN interface name contains illegal, whitespace, or control characters".into(),
        });
    }
    Ok(())
}

/// TUN virtual interface configuration persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunConfig {
    /// Network stack (`"mips"`, `"system"`, `"gvisor"`, or `"mixed"`).
    pub stack: String,
    /// Whether the kernel should automatically configure OS routing tables.
    pub auto_route: bool,
    /// Whether strict route enforcement is enabled.
    pub strict_route: bool,
    /// DNS hijack rules (for example `["any:53", "tcp://any:53"]`).
    pub dns_hijack: Vec<String>,
    /// Virtual interface MTU (validated `>= 1280`).
    pub mtu: u16,
    /// CIDR address ranges excluded from TUN routing.
    pub route_exclude_address: Vec<String>,
    /// Network interface names excluded from TUN auto-routing (`exclude-interface`).
    pub exclude_interface: Vec<String>,
    /// Network interface names explicitly included in TUN routing (`include-interface`).
    pub include_interface: Vec<String>,
    /// Optional override for Mihomo `auto-detect-interface` (`None` defaults to `true`).
    pub auto_detect_interface: Option<bool>,
}

impl Default for TunConfig {
    fn default() -> Self {
        Self {
            stack: "mips".into(),
            auto_route: true,
            strict_route: false,
            dns_hijack: DEFAULT_TUN_DNS_HIJACK
                .iter()
                .map(|entry| (*entry).to_owned())
                .collect(),
            mtu: DEFAULT_TUN_MTU,
            route_exclude_address: Vec::new(),
            exclude_interface: Vec::new(),
            include_interface: Vec::new(),
            auto_detect_interface: None,
        }
    }
}

impl TunConfig {
    /// Returns the safe default TUN configuration (`stack = "mips"`, `strict_route = false`, `mtu = 1500`).
    pub fn safe_defaults() -> Self {
        Self::default()
    }

    /// Returns the effective `auto-detect-interface` boolean (`true` when `None`).
    pub const fn effective_auto_detect_interface(&self) -> bool {
        match self.auto_detect_interface {
            Some(value) => value,
            None => true,
        }
    }

    /// Normalizes string/list fields and validates TUN invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let normalized_stack = self.stack.trim().to_ascii_lowercase();
        match normalized_stack.as_str() {
            "mips" | "system" | "gvisor" | "mixed" => {
                self.stack = normalized_stack;
            }
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "tun.stack",
                    value: self.stack.clone(),
                    reason: "expected one of \"mips\", \"system\", \"gvisor\", or \"mixed\"".into(),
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

        self.dns_hijack = clean_string_list(&self.dns_hijack);
        self.route_exclude_address = clean_string_list(&self.route_exclude_address);
        self.exclude_interface = clean_string_list(&self.exclude_interface);
        self.include_interface = clean_string_list(&self.include_interface);

        Ok(())
    }
}
