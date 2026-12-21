//! Shell-specific terminal proxy environment variable command formatting and LAN IP resolution.
//!
//! Re-exported from [`verve_core::terminal_proxy`] so Overview, Titlebar, Command Palette, and
//! System Tray share the exact same headless shell resolution and 6-shell `no_proxy` formatting.

pub use verve_core::terminal_proxy::{
    DEFAULT_NO_PROXY, LOOPBACK_PROXY_HOST, TerminalShell, detect_primary_lan_ipv4,
    format_terminal_proxy_command, resolve_terminal_proxy_host, select_primary_lan_ipv4,
};
