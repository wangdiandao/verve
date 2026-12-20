//! Linux/Unix OS integration implementations.

pub(crate) mod elevation;
pub(crate) mod hotkey;
pub(crate) mod instance;
pub(crate) mod netinfo;
pub(crate) mod power_net;
pub(crate) mod shell_open;
#[cfg(target_os = "linux")]
pub(crate) mod sysproxy;
pub(crate) mod tray;

use crate::capabilities::{DefaultShellKind, PlatformCapabilities, PlatformKind};

/// Static capability descriptor for Linux.
pub(crate) const fn capabilities() -> PlatformCapabilities {
    PlatformCapabilities {
        platform: PlatformKind::Linux,
        supports_global_hotkeys: false,
        supports_tun_service: true,
        supports_setcap_tun: true,
        supports_netinfo: true,
        supports_power_net_events: false,
        supports_working_set_trim: false,
        supports_shell_open: true,
        supports_privilege_elevation: true,
        default_shell: DefaultShellKind::Bash,
    }
}

/// Working-set trimming is Windows-specific; no-op on Linux.
pub(crate) fn trim_process_working_set() -> bool {
    false
}

/// Core default Linux system proxy bypass patterns (CIDR + local domains).
pub(crate) fn default_sysproxy_bypass_core() -> Vec<String> {
    [
        "localhost",
        "127.0.0.1",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",
        "169.254.0.0/16",
        "::1",
        "*.local",
        "*.lan",
        "*.internal",
        "*.home.arpa",
        "*.localdomain",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Extended default Linux bypass patterns (empty: Linux natively accepts CIDR `100.64.0.0/10`
/// inside [`default_sysproxy_bypass_core`]).
pub(crate) fn default_sysproxy_bypass_extended() -> Vec<String> {
    Vec::new()
}

/// Battle-tested default Linux system proxy bypass patterns (CIDR + local domains).
pub(crate) fn default_sysproxy_bypass() -> Vec<String> {
    default_sysproxy_bypass_core()
}

/// Separator used when joining Linux proxy bypass entries.
pub(crate) const SYSPROXY_BYPASS_SEPARATOR: &str = ",";
