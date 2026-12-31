//! OS-level integration primitives for Verve.
//!
//! Provides host capability discovery ([`PlatformCapabilities`]), event broadcasting
//! ([`OsEvent`], [`OsEventBus`]), sleep/wake and network-change monitoring ([`PowerNetMonitor`]),
//! system proxy takeover, default bypass presets and crash self-healing ([`SystemProxyManager`]),
//! single-instance locking and deep-link activation forwarding ([`SingleInstanceGuard`],
//! [`ActivationListener`]), login auto-launch ([`AutoLaunchManager`]), safe OS file/URL opening
//! ([`ShellOpener`]), privilege elevation ([`PrivilegeElevator`]), global hotkeys
//! ([`GlobalHotkeyManager`]), sanitized local network interface snapshots
//! ([`collect_network_interfaces`]), and cross-platform tray adapters ([`TrayBackend`]).

pub mod autolaunch;
pub mod capabilities;
pub mod elevation;
pub mod events;
pub mod hotkey;
pub mod identity;
pub mod instance;
pub mod netinfo;
pub mod network_identity;
mod platform;
pub mod power_net;
pub mod shell_open;
pub mod sysproxy;
pub mod tray;
#[cfg(windows)]
pub use platform::windows::uwp;

use thiserror::Error;

pub use autolaunch::{
    AutoLaunchBackend, AutoLaunchManager, InMemoryAutoLaunchBackend, OsAutoLaunchBackend,
};
pub use capabilities::{DefaultShellKind, PlatformCapabilities, PlatformKind};
pub use elevation::{
    DEFAULT_DIAGNOSTIC_TAIL_LINES, DEFAULT_ELEVATED_TIMEOUT, ElevatedCommandResult,
    ElevatedRunOptions, OsPrivilegeElevator, PrivilegeElevator, TunCapabilityStatus,
    check_tun_capability, is_process_elevated, read_diagnostic_log_tail, run_elevated,
    run_elevated_with_options,
};
pub use events::{DEFAULT_EVENT_BUS_CAPACITY, OsEvent, OsEventBus};
pub use hotkey::{
    GlobalHotkeyManager, HotkeyAction, HotkeyConflictWarning, HotkeyKey, HotkeyModifiers,
    HotkeyParseError, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
    HotkeySyncReport,
};
pub use identity::{WindowsServiceScmState, current_user_id};
#[cfg(windows)]
pub use identity::{
    current_session_id, query_windows_service_state, verify_named_pipe_server,
    windows_system_uptime,
};
pub use instance::{
    ActivationListener, SingleInstanceGuard, default_activation_endpoint,
    extract_deep_link_from_args, notify_primary_instance, notify_primary_instance_with_url,
};
pub use netinfo::{
    NetworkInterfaceSummary, PhysicalOutboundAddrs, TcpPortUsage, collect_network_interfaces,
    discover_physical_outbound_addrs, flush_dns_cache, inspect_tcp_port_usage,
};
pub use network_identity::{
    LocalNetworkId, NetworkIdentity, NetworkIdentityBackend, NetworkInterfaceKind,
    OsNetworkIdentityBackend,
};
pub use power_net::PowerNetMonitor;
pub use shell_open::{
    OsShellOpener, ShellOpener, launch_installer, open_path, open_url, reveal_in_file_manager,
};
pub use sysproxy::{
    InMemorySystemProxyBackend, OsSystemProxyBackend, ParsedProxyServer, ResolvedBypass,
    SystemProxyBackend, SystemProxyConnectionState, SystemProxyManager, SystemProxySnapshot,
    SystemProxyState, TakeoverMarker, WINDOWS_MAX_BYPASS_CHARS, default_sysproxy_bypass,
    default_sysproxy_bypass_core, default_sysproxy_bypass_extended, effective_sysproxy_bypass,
    format_proxy_server, join_bypass_list, normalize_bypass_entries, parse_proxy_server,
    resolve_sysproxy_bypass,
};
#[cfg(target_os = "linux")]
pub use tray::LinuxKsniTray;
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub use tray::NativeTray;
pub use tray::{
    HeadlessTrayBackend, LeftClickDebouncer, MAX_TRAY_GROUPS, MAX_TRAY_NODES_PER_GROUP,
    MAX_TRAY_NODES_SINGLE_GROUP, MAX_TRAY_PROFILES, MAX_TRAY_TOTAL_DYNAMIC_ITEMS,
    MIN_TRAY_NODES_PER_GROUP, RETAINED_MENU_GENERATIONS, TRAY_LEFT_CLICK_DEBOUNCE,
    TRAY_LEFT_CLICK_DEBOUNCE_MAX, TrayAction, TrayBackend, TrayDynamicMenu, TrayIconState,
    TrayMenuLabels, TrayMenuState, TrayMoreItem, TrayOutboundGroup, TrayOutboundNodeItem,
    TrayProfileItem, TrayRichAction, adaptive_tray_nodes_per_group, bounded_tray_indices,
    create_platform_tray, create_platform_tray_with_rich_actions, render_tray_icon_rgba,
    render_tray_template_icon_rgba, resolve_left_click_debounce,
};

/// Errors returned by OS integration adapters.
#[derive(Debug, Error)]
pub enum SysError {
    /// Requested OS integration capability is not supported on this platform.
    #[error("OS integration capability is not supported: {0}")]
    Unsupported(&'static str),
    /// System proxy backend error.
    #[error("system proxy error: {0}")]
    Proxy(String),
    /// Single-instance guard error.
    #[error("single-instance error: {0}")]
    SingleInstance(String),
    /// Auto-launch adapter error.
    #[error("auto-launch error: {0}")]
    AutoLaunch(String),
    /// Global hotkey adapter error.
    #[error("hotkey adapter error: {0}")]
    Hotkey(String),
    /// System tray backend error.
    #[error("tray adapter error: {0}")]
    Tray(String),
    /// Native OS file/URL opening error.
    #[error("shell open error: {0}")]
    ShellOpen(String),
    /// OS privilege elevation error.
    #[error("privilege elevation error: {0}")]
    Elevation(String),
    /// JSON serialization or deserialization failed.
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// Underlying I/O error returned by platform APIs.
    #[error("OS integration I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Hints the OS memory manager to trim the current process working set.
///
/// Intended to be called after closing the desktop window so pages released by dropped
/// GPU/UI buffers are promptly returned to the Windows standby list. Returns `true` when
/// the OS accepted the trim request, or `false` on unsupported platforms or OS errors.
pub fn trim_process_working_set() -> bool {
    platform::trim_process_working_set()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn windows_trim_process_working_set_succeeds() {
        assert!(trim_process_working_set());
    }
}
