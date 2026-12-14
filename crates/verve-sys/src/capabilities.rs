//! Runtime host OS capability descriptors for cross-platform feature gating.

use serde::{Deserialize, Serialize};

/// Host operating system family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformKind {
    /// Microsoft Windows.
    Windows,
    /// Apple macOS.
    MacOs,
    /// Linux desktop/server.
    Linux,
    /// Other Unix-like or unsupported target.
    Other,
}

/// Recommended interactive terminal shell syntax for the current platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultShellKind {
    /// Windows PowerShell (`$env:HTTP_PROXY=...`).
    PowerShell,
    /// Zsh (`export http_proxy=...`), default on macOS.
    Zsh,
    /// Bash / POSIX sh (`export http_proxy=...`), default on Linux.
    Bash,
}

/// Static capability flags describing OS integrations available on the current platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlatformCapabilities {
    /// Host operating system family.
    pub platform: PlatformKind,
    /// Whether native OS global hotkey registration is supported.
    pub supports_global_hotkeys: bool,
    /// Whether privileged `verve-service` TUN supervision is supported.
    pub supports_tun_service: bool,
    /// Whether Linux `setcap cap_net_admin,cap_net_bind_service+ep` daemonless TUN is applicable.
    pub supports_setcap_tun: bool,
    /// Whether in-process local network interface enumeration is implemented.
    pub supports_netinfo: bool,
    /// Whether native sleep/wake and network-change OS event listeners are implemented.
    pub supports_power_net_events: bool,
    /// Whether OS working-set memory trimming is supported when closing the UI window.
    pub supports_working_set_trim: bool,
    /// Whether native OS file/URL opening (`ShellOpener`) is supported.
    pub supports_shell_open: bool,
    /// Whether interactive privilege elevation (`runas` / `osascript` / `pkexec`) is supported.
    pub supports_privilege_elevation: bool,
    /// Recommended terminal proxy shell syntax for this OS.
    pub default_shell: DefaultShellKind,
}

impl PlatformCapabilities {
    /// Returns the capability descriptor for the current target OS.
    pub const fn current() -> Self {
        crate::platform::capabilities()
    }

    /// Returns `true` on platforms where Direct Mode TUN requires OS process elevation (such as
    /// Windows Wintun) rather than daemonless capability bits (`setcap`) or non-elevated setups.
    pub const fn requires_elevated_direct_tun(&self) -> bool {
        matches!(self.platform, PlatformKind::Windows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_platform_capabilities_match_compile_target() {
        let caps = PlatformCapabilities::current();
        assert!(caps.supports_shell_open);
        assert!(caps.supports_tun_service);
        assert!(caps.supports_netinfo);

        #[cfg(windows)]
        {
            assert_eq!(caps.platform, PlatformKind::Windows);
            assert_eq!(caps.default_shell, DefaultShellKind::PowerShell);
            assert!(caps.supports_global_hotkeys);
            assert!(caps.supports_power_net_events);
            assert!(caps.supports_working_set_trim);
            assert!(!caps.supports_setcap_tun);
            assert!(caps.requires_elevated_direct_tun());
        }

        #[cfg(target_os = "macos")]
        {
            assert_eq!(caps.platform, PlatformKind::MacOs);
            assert_eq!(caps.default_shell, DefaultShellKind::Zsh);
            assert!(!caps.supports_setcap_tun);
            assert!(!caps.requires_elevated_direct_tun());
        }

        #[cfg(target_os = "linux")]
        {
            assert_eq!(caps.platform, PlatformKind::Linux);
            assert_eq!(caps.default_shell, DefaultShellKind::Bash);
            assert!(caps.supports_setcap_tun);
            assert!(!caps.requires_elevated_direct_tun());
        }
    }
}
