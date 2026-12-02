use serde::{Deserialize, Serialize};

use crate::ConfigError;

use super::clean_string_list;

/// Minimum permitted IPv6/TUN interface MTU.
const MIN_TUN_MTU: u16 = 1280;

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

        self.dns_hijack = clean_string_list(&self.dns_hijack);
        self.route_exclude_address = clean_string_list(&self.route_exclude_address);

        Ok(())
    }
}
