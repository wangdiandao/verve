//! macOS OS integration implementations.

pub(crate) mod elevation;
pub(crate) mod hotkey;
pub(crate) mod instance;
pub(crate) mod netinfo;
pub(crate) mod power_net;
pub(crate) mod shell_open;
pub(crate) mod tray;

use crate::capabilities::{DefaultShellKind, PlatformCapabilities, PlatformKind};

/// Static capability descriptor for macOS.
pub(crate) const fn capabilities() -> PlatformCapabilities {
    PlatformCapabilities {
        platform: PlatformKind::MacOs,
        supports_global_hotkeys: false,
        supports_tun_service: true,
        supports_setcap_tun: false,
        supports_netinfo: true,
        supports_power_net_events: false,
        supports_working_set_trim: false,
        supports_shell_open: true,
        supports_privilege_elevation: true,
        default_shell: DefaultShellKind::Zsh,
    }
}

/// Working-set trimming is Windows-specific; no-op on macOS.
pub(crate) fn trim_process_working_set() -> bool {
    false
}

/// Core default macOS system proxy bypass patterns (CIDR + local domains).
pub(crate) fn default_sysproxy_bypass_core() -> Vec<String> {
    [
        "127.0.0.1",
        "192.168.0.0/16",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "100.64.0.0/10",
        "169.254.0.0/16",
        "localhost",
        "*.local",
        "*.lan",
        "*.internal",
        "*.home.arpa",
        "*.localdomain",
        "::1",
        "<local>",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Extended default macOS bypass patterns (empty: macOS natively accepts CIDR `100.64.0.0/10`
/// inside [`default_sysproxy_bypass_core`]).
pub(crate) fn default_sysproxy_bypass_extended() -> Vec<String> {
    Vec::new()
}

/// Battle-tested default macOS system proxy bypass patterns (CIDR + local domains).
pub(crate) fn default_sysproxy_bypass() -> Vec<String> {
    default_sysproxy_bypass_core()
}

/// Separator used when joining macOS proxy bypass entries.
pub(crate) const SYSPROXY_BYPASS_SEPARATOR: &str = ",";
