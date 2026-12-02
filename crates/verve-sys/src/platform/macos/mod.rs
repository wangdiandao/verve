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

/// Battle-tested default macOS system proxy bypass patterns (CIDR + local domains).
pub(crate) fn default_sysproxy_bypass() -> Vec<String> {
    [
        "127.0.0.1",
        "192.168.0.0/16",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "100.64.0.0/10",
        "localhost",
        "*.local",
        "::1",
        "<local>",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Separator used when joining macOS proxy bypass entries.
pub(crate) const SYSPROXY_BYPASS_SEPARATOR: &str = ",";
