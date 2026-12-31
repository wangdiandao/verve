//! Windows OS integration implementations.

pub(crate) mod elevation;
pub(crate) mod hotkey;
pub(crate) mod identity;
pub(crate) mod instance;
pub(crate) mod netinfo;
pub(crate) mod power_net;
pub(crate) mod shell_open;
pub(crate) mod sysproxy;
pub(crate) mod tray;
pub mod uwp;

use crate::capabilities::{DefaultShellKind, PlatformCapabilities, PlatformKind};

/// Static capability descriptor for Windows.
pub(crate) const fn capabilities() -> PlatformCapabilities {
    PlatformCapabilities {
        platform: PlatformKind::Windows,
        supports_global_hotkeys: true,
        supports_tun_service: true,
        supports_setcap_tun: false,
        supports_netinfo: true,
        supports_power_net_events: true,
        supports_working_set_trim: true,
        supports_shell_open: true,
        supports_privilege_elevation: true,
        default_shell: DefaultShellKind::PowerShell,
    }
}

/// Hints the Windows memory manager to trim the current process working set.
pub(crate) fn trim_process_working_set() -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    // SAFETY: Passing `usize::MAX` for both min and max working set sizes is the
    // documented Win32 sentinel requesting a working set trim for the current process.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) != 0 }
}

/// Core default Windows system proxy bypass patterns (WinINET wildcard syntax, 249 UTF-16 code
/// units when `;`-joined): loopback, RFC1918 private ranges, IPv4 link-local (`169.254.*`), common
/// LAN domain suffixes, and `<local>`.
///
/// Note: WinINET `InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION)` interprets `:` as a
/// `host:port` separator and rejects bare IPv6 literals like `::1` with `ERROR_INVALID_PARAMETER`
/// (os error 87), so IPv6 entries must use bracketed form (`[::1]`). Wildcard IPv6 (`[fe80::*]`)
/// is intentionally omitted for WinINET/Chromium compatibility.
pub(crate) fn default_sysproxy_bypass_core() -> Vec<String> {
    [
        "localhost",
        "127.*",
        "[::1]",
        "10.*",
        "172.16.*",
        "172.17.*",
        "172.18.*",
        "172.19.*",
        "172.20.*",
        "172.21.*",
        "172.22.*",
        "172.23.*",
        "172.24.*",
        "172.25.*",
        "172.26.*",
        "172.27.*",
        "172.28.*",
        "172.29.*",
        "172.30.*",
        "172.31.*",
        "192.168.*",
        "169.254.*",
        "*.local",
        "*.lan",
        "*.internal",
        "*.home.arpa",
        "*.localdomain",
        "<local>",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Extended default Windows system proxy bypass patterns (`100.64.0.0/10` CGNAT / Tailscale
/// expanded into 64 WinINET octet wildcards, 604 UTF-16 code units when appended with `;`).
///
/// Allocated after user custom bypass entries within the 2000 UTF-16 code unit WinINET budget so
/// long custom bypass lists are never truncated by defaults.
pub(crate) fn default_sysproxy_bypass_extended() -> Vec<String> {
    (64u8..=127u8)
        .map(|octet| format!("100.{octet}.*"))
        .collect()
}

/// Complete default Windows system proxy bypass patterns (core + extended with `<local>` last,
/// totaling 853 / 2000 UTF-16 code units when `;`-joined).
pub(crate) fn default_sysproxy_bypass() -> Vec<String> {
    let mut core = default_sysproxy_bypass_core();
    let local = core.pop();
    core.extend(default_sysproxy_bypass_extended());
    if let Some(local) = local {
        core.push(local);
    }
    core
}

/// Separator used when joining Windows WinINET proxy bypass entries.
pub(crate) const SYSPROXY_BYPASS_SEPARATOR: &str = ";";
