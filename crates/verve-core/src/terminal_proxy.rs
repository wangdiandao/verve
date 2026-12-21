//! Shell-specific terminal proxy environment variable command formatting and LAN IP resolution.

use std::net::Ipv4Addr;

use verve_sys::{NetworkInterfaceSummary, collect_network_interfaces};

/// Default loopback host used for local terminal proxy commands.
pub const LOOPBACK_PROXY_HOST: &str = "127.0.0.1";

/// Default local-bypass list exported via `no_proxy` in copied terminal proxy commands.
pub const DEFAULT_NO_PROXY: &str = "localhost,127.0.0.1,::1";

/// Supported desktop terminal shells for copying proxy environment commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalShell {
    /// Windows PowerShell / PowerShell 7 (`$env:...`).
    PowerShell,
    /// GNU Bash (`export ...`).
    Bash,
    /// Z shell (`export ...`).
    Zsh,
    /// Friendly Interactive Shell (`set -x ...`).
    Fish,
    /// Nushell (`$env.http_proxy = "..."`).
    Nushell,
    /// Windows Command Prompt (`set ... && ...`).
    Cmd,
}

impl TerminalShell {
    /// All supported terminal shells in display order.
    pub const ALL: [Self; 6] = [
        Self::PowerShell,
        Self::Bash,
        Self::Zsh,
        Self::Fish,
        Self::Nushell,
        Self::Cmd,
    ];

    /// Returns the platform-appropriate default shell (`PowerShell` on Windows, `Zsh` on macOS,
    /// `Bash` on Linux/other Unix).
    #[must_use]
    pub const fn default_for_platform() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::PowerShell
        }
        #[cfg(target_os = "macos")]
        {
            Self::Zsh
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Self::Bash
        }
    }

    /// Parses a persisted `local.toml` `terminal_shell` identifier (case-insensitive).
    #[must_use]
    pub fn from_config_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "powershell" | "pwsh" => Some(Self::PowerShell),
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            "nushell" => Some(Self::Nushell),
            "cmd" => Some(Self::Cmd),
            _ => None,
        }
    }

    /// Resolves the effective terminal shell from an optional persisted `local.terminal_shell`
    /// value, falling back to [`Self::default_for_platform`] when unset or unrecognized.
    #[must_use]
    pub fn resolve_preferred(configured: Option<&str>) -> Self {
        configured
            .and_then(Self::from_config_str)
            .unwrap_or_else(Self::default_for_platform)
    }

    /// Stable element/selector and `local.toml` identifier string for this shell.
    #[must_use]
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::PowerShell => "powershell",
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
            Self::Nushell => "nushell",
            Self::Cmd => "cmd",
        }
    }

    /// Human-readable display label for this shell.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Bash => "Bash",
            Self::Zsh => "Zsh",
            Self::Fish => "Fish",
            Self::Nushell => "Nushell",
            Self::Cmd => "CMD",
        }
    }
}

/// Formats a one-line shell command exporting `http_proxy`, `https_proxy`, `all_proxy`, and
/// `no_proxy` (`localhost,127.0.0.1,::1`) pointing to `host:port`.
#[must_use]
pub fn format_terminal_proxy_command(shell: TerminalShell, host: &str, port: u16) -> String {
    match shell {
        TerminalShell::PowerShell => format!(
            "$env:http_proxy=\"http://{host}:{port}\"; $env:https_proxy=\"http://{host}:{port}\"; $env:all_proxy=\"socks5://{host}:{port}\"; $env:no_proxy=\"{DEFAULT_NO_PROXY}\""
        ),
        TerminalShell::Bash | TerminalShell::Zsh => format!(
            "export http_proxy=http://{host}:{port} https_proxy=http://{host}:{port} all_proxy=socks5://{host}:{port} no_proxy={DEFAULT_NO_PROXY}"
        ),
        TerminalShell::Fish => format!(
            "set -x http_proxy http://{host}:{port}; set -x https_proxy http://{host}:{port}; set -x all_proxy socks5://{host}:{port}; set -x no_proxy {DEFAULT_NO_PROXY}"
        ),
        TerminalShell::Nushell => format!(
            "$env.http_proxy = \"http://{host}:{port}\"; $env.https_proxy = \"http://{host}:{port}\"; $env.all_proxy = \"socks5://{host}:{port}\"; $env.no_proxy = \"{DEFAULT_NO_PROXY}\""
        ),
        TerminalShell::Cmd => format!(
            "set http_proxy=http://{host}:{port} && set https_proxy=http://{host}:{port} && set all_proxy=socks5://{host}:{port} && set no_proxy={DEFAULT_NO_PROXY}"
        ),
    }
}

/// Selects the primary non-loopback, non-TUN, active IPv4 LAN address from `interfaces`.
///
/// Prefers RFC 1918 private LAN addresses (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`)
/// over other routable unicast IPv4 addresses, while rejecting loopback, unspecified, and
/// link-local (`169.254.0.0/16`) addresses.
#[must_use]
pub fn select_primary_lan_ipv4(interfaces: &[NetworkInterfaceSummary]) -> Option<String> {
    let mut fallback: Option<String> = None;
    for iface in interfaces {
        if !iface.is_up || iface.is_loopback || iface.is_tun_like {
            continue;
        }
        for raw in &iface.ipv4_addrs {
            let Ok(ip) = raw.trim().parse::<Ipv4Addr>() else {
                continue;
            };
            if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
                continue;
            }
            if ip.is_private() {
                return Some(ip.to_string());
            }
            if fallback.is_none() {
                fallback = Some(ip.to_string());
            }
        }
    }
    fallback
}

/// Detects the primary non-loopback IPv4 LAN address on this host.
#[must_use]
pub fn detect_primary_lan_ipv4() -> Option<String> {
    select_primary_lan_ipv4(&collect_network_interfaces())
}

/// Resolves the host used in the terminal proxy command: returns `lan_ip` only when `allow_lan`
/// and `use_lan_ip` are both enabled and `lan_ip` is non-empty; otherwise falls back to
/// [`LOOPBACK_PROXY_HOST`] (`127.0.0.1`).
#[must_use]
pub fn resolve_terminal_proxy_host(
    allow_lan: bool,
    use_lan_ip: bool,
    lan_ip: Option<&str>,
) -> &str {
    if allow_lan
        && use_lan_ip
        && let Some(ip) = lan_ip.map(str::trim).filter(|ip| !ip.is_empty())
    {
        return ip;
    }
    LOOPBACK_PROXY_HOST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_all_six_shells_with_loopback_host_port_and_no_proxy() {
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::PowerShell, "127.0.0.1", 7897),
            "$env:http_proxy=\"http://127.0.0.1:7897\"; $env:https_proxy=\"http://127.0.0.1:7897\"; $env:all_proxy=\"socks5://127.0.0.1:7897\"; $env:no_proxy=\"localhost,127.0.0.1,::1\""
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Bash, "127.0.0.1", 7897),
            "export http_proxy=http://127.0.0.1:7897 https_proxy=http://127.0.0.1:7897 all_proxy=socks5://127.0.0.1:7897 no_proxy=localhost,127.0.0.1,::1"
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Zsh, "127.0.0.1", 7897),
            "export http_proxy=http://127.0.0.1:7897 https_proxy=http://127.0.0.1:7897 all_proxy=socks5://127.0.0.1:7897 no_proxy=localhost,127.0.0.1,::1"
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Fish, "127.0.0.1", 7897),
            "set -x http_proxy http://127.0.0.1:7897; set -x https_proxy http://127.0.0.1:7897; set -x all_proxy socks5://127.0.0.1:7897; set -x no_proxy localhost,127.0.0.1,::1"
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Nushell, "127.0.0.1", 7897),
            "$env.http_proxy = \"http://127.0.0.1:7897\"; $env.https_proxy = \"http://127.0.0.1:7897\"; $env.all_proxy = \"socks5://127.0.0.1:7897\"; $env.no_proxy = \"localhost,127.0.0.1,::1\""
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Cmd, "127.0.0.1", 7897),
            "set http_proxy=http://127.0.0.1:7897 && set https_proxy=http://127.0.0.1:7897 && set all_proxy=socks5://127.0.0.1:7897 && set no_proxy=localhost,127.0.0.1,::1"
        );
    }

    #[test]
    fn parses_config_strings_and_resolves_preferred_shell() {
        for shell in TerminalShell::ALL {
            assert_eq!(TerminalShell::from_config_str(shell.id_str()), Some(shell));
            assert_eq!(
                TerminalShell::resolve_preferred(Some(&format!(
                    " {} ",
                    shell.id_str().to_uppercase()
                ))),
                shell
            );
        }
        assert_eq!(TerminalShell::from_config_str("tcsh"), None);
        assert_eq!(
            TerminalShell::resolve_preferred(None),
            TerminalShell::default_for_platform()
        );
        assert_eq!(
            TerminalShell::resolve_preferred(Some("unknown")),
            TerminalShell::default_for_platform()
        );
    }

    #[test]
    fn formats_nushell_and_custom_lan_host_and_platform_default() {
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Nushell, "192.168.1.10", 10808),
            "$env.http_proxy = \"http://192.168.1.10:10808\"; $env.https_proxy = \"http://192.168.1.10:10808\"; $env.all_proxy = \"socks5://192.168.1.10:10808\"; $env.no_proxy = \"localhost,127.0.0.1,::1\""
        );
        assert_eq!(
            format_terminal_proxy_command(TerminalShell::Bash, "192.168.1.10", 10808),
            "export http_proxy=http://192.168.1.10:10808 https_proxy=http://192.168.1.10:10808 all_proxy=socks5://192.168.1.10:10808 no_proxy=localhost,127.0.0.1,::1"
        );
        assert_eq!(TerminalShell::ALL.len(), 6);
        assert_eq!(TerminalShell::Nushell.id_str(), "nushell");
        assert_eq!(TerminalShell::Nushell.label(), "Nushell");

        #[cfg(target_os = "windows")]
        assert_eq!(
            TerminalShell::default_for_platform(),
            TerminalShell::PowerShell
        );

        #[cfg(target_os = "macos")]
        assert_eq!(TerminalShell::default_for_platform(), TerminalShell::Zsh);

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        assert_eq!(TerminalShell::default_for_platform(), TerminalShell::Bash);
    }

    #[test]
    fn selects_primary_lan_ipv4_ignoring_loopback_tun_down_and_link_local() {
        let interfaces = vec![
            NetworkInterfaceSummary {
                name: "Loopback".into(),
                ipv4_addrs: vec!["127.0.0.1".into()],
                is_up: true,
                is_loopback: true,
                is_tun_like: false,
                ..Default::default()
            },
            NetworkInterfaceSummary {
                name: "utun0".into(),
                ipv4_addrs: vec!["198.18.0.1".into()],
                is_up: true,
                is_loopback: false,
                is_tun_like: true,
                ..Default::default()
            },
            NetworkInterfaceSummary {
                name: "Ethernet (Down)".into(),
                ipv4_addrs: vec!["192.168.0.50".into()],
                is_up: false,
                is_loopback: false,
                is_tun_like: false,
                ..Default::default()
            },
            NetworkInterfaceSummary {
                name: "LinkLocal".into(),
                ipv4_addrs: vec!["169.254.12.34".into()],
                is_up: true,
                is_loopback: false,
                is_tun_like: false,
                ..Default::default()
            },
            NetworkInterfaceSummary {
                name: "Wi-Fi".into(),
                ipv4_addrs: vec!["192.168.31.42".into()],
                is_up: true,
                is_loopback: false,
                is_tun_like: false,
                ..Default::default()
            },
        ];

        assert_eq!(
            select_primary_lan_ipv4(&interfaces).as_deref(),
            Some("192.168.31.42")
        );
        assert_eq!(select_primary_lan_ipv4(&[]), None);
    }

    #[test]
    fn resolves_terminal_proxy_host_respecting_allow_lan_and_toggle() {
        assert_eq!(
            resolve_terminal_proxy_host(false, true, Some("192.168.1.5")),
            "127.0.0.1"
        );
        assert_eq!(
            resolve_terminal_proxy_host(true, false, Some("192.168.1.5")),
            "127.0.0.1"
        );
        assert_eq!(
            resolve_terminal_proxy_host(true, true, Some("192.168.1.5")),
            "192.168.1.5"
        );
        assert_eq!(resolve_terminal_proxy_host(true, true, None), "127.0.0.1");
        assert_eq!(
            resolve_terminal_proxy_host(true, true, Some("   ")),
            "127.0.0.1"
        );
    }
}
