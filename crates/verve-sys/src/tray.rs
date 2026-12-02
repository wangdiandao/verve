//! Cross-platform system tray adapter, dynamic submenus, procedural RGBA icon renderer,
//! and headless test backend.

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::SysError;

/// Visual state represented by the system tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TrayIconState {
    /// Kernel idle or proxy takeover disabled.
    #[default]
    Idle,
    /// System proxy takeover active.
    SystemProxy,
    /// TUN virtual interface active.
    Tun,
}

/// Localized text labels for OS system tray menu items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayMenuLabels {
    /// Menu item label when the main window is hidden.
    pub show_window: String,
    /// Menu item label when the main window is visible.
    pub hide_window: String,
    /// Menu item label for `rule` proxy mode.
    pub mode_rule: String,
    /// Menu item label for `global` proxy mode.
    pub mode_global: String,
    /// Menu item label for `direct` proxy mode.
    pub mode_direct: String,
    /// Menu item label for system proxy toggle.
    pub system_proxy: String,
    /// Menu item label for TUN mode toggle.
    pub tun_mode: String,
    /// Menu item label for exiting the application.
    pub quit: String,
}

impl Default for TrayMenuLabels {
    fn default() -> Self {
        Self {
            show_window: "Show Verve".into(),
            hide_window: "Hide Verve".into(),
            mode_rule: "Mode: Rule".into(),
            mode_global: "Mode: Global".into(),
            mode_direct: "Mode: Direct".into(),
            system_proxy: "System Proxy".into(),
            tun_mode: "TUN Mode".into(),
            quit: "Quit".into(),
        }
    }
}

/// Snapshot of UI and proxy runtime state reflected by the tray menu and icon.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrayMenuState {
    /// Whether the main application window is currently visible.
    pub window_visible: bool,
    /// Active proxy mode label (`"rule"`, `"global"`, `"direct"`).
    pub proxy_mode: String,
    /// Whether OS system proxy takeover is enabled.
    pub system_proxy_enabled: bool,
    /// Whether TUN mode is enabled.
    pub tun_enabled: bool,
    /// Localized labels rendered into the OS tray context menu.
    #[serde(default)]
    pub labels: TrayMenuLabels,
}

impl TrayMenuState {
    /// Derives the corresponding [`TrayIconState`] from the active proxy/TUN flags.
    pub fn icon_state(&self) -> TrayIconState {
        if self.tun_enabled {
            TrayIconState::Tun
        } else if self.system_proxy_enabled {
            TrayIconState::SystemProxy
        } else {
            TrayIconState::Idle
        }
    }

    /// Returns the localized label matching the active [`Self::proxy_mode`].
    pub fn active_mode_label(&self) -> &str {
        if self.proxy_mode.eq_ignore_ascii_case("global") {
            &self.labels.mode_global
        } else if self.proxy_mode.eq_ignore_ascii_case("direct") {
            &self.labels.mode_direct
        } else {
            &self.labels.mode_rule
        }
    }
}

/// Profile entry rendered in the tray's dynamic `Profiles` submenu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayProfileItem {
    /// Stable profile identifier passed back in [`TrayRichAction::SelectProfile`].
    pub id: String,
    /// Display name shown in the submenu.
    pub name: String,
    /// Whether this profile is currently active (shown with a checkmark).
    pub active: bool,
}

/// Outbound node entry rendered in the tray's primary selector group submenu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayOutboundNodeItem {
    /// Proxy node name.
    pub name: String,
    /// Optional cached latency in milliseconds rendered alongside the node name.
    pub delay_ms: Option<u32>,
    /// Whether this node is currently selected in the group.
    pub active: bool,
}

/// Primary selector group rendered as a dynamic tray submenu for one-click node switching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayOutboundGroup {
    /// Selector group name (for example `"Proxy"` or `"节点选择"`).
    pub name: String,
    /// Currently active outbound node name, if any.
    pub selected: Option<String>,
    /// Candidate nodes within this group.
    pub nodes: Vec<TrayOutboundNodeItem>,
}

/// Optional dynamic tray menu sections (Profiles submenu, Primary Outbound submenu, Restart Kernel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayDynamicMenu {
    /// Profiles listed inside the `Profiles` submenu (hidden when empty).
    pub profiles: Vec<TrayProfileItem>,
    /// Primary outbound selector group submenu (hidden when `None` or empty).
    pub primary_group: Option<TrayOutboundGroup>,
    /// Localized label for the `Profiles` submenu.
    pub profiles_label: String,
    /// Localized label for the primary outbound group submenu.
    pub outbound_label: String,
    /// Localized label for the `Restart Kernel` item.
    pub restart_kernel_label: String,
    /// Whether to display the `Restart Kernel` item in the tray menu.
    pub show_restart_kernel: bool,
}

impl Default for TrayDynamicMenu {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            primary_group: None,
            profiles_label: "Profiles".into(),
            outbound_label: "Outbound".into(),
            restart_kernel_label: "Restart Kernel".into(),
            show_restart_kernel: false,
        }
    }
}

/// User actions emitted by tray clicks and core tray context menu items.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrayAction {
    /// Toggle main application window visibility.
    ToggleWindow,
    /// Show and focus the main application window.
    ShowWindow,
    /// Switch the kernel routing mode (`"rule"`, `"global"`, `"direct"`).
    SetProxyMode(String),
    /// Toggle OS system proxy takeover.
    ToggleSystemProxy,
    /// Toggle TUN virtual interface mode.
    ToggleTun,
    /// Exit the application cleanly.
    Quit,
}

/// Extended tray actions covering both core [`TrayAction`] items and dynamic menu actions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrayRichAction {
    /// Core legacy tray action.
    Basic(TrayAction),
    /// Switch active profile from the dynamic `Profiles` submenu.
    SelectProfile(String),
    /// Switch outbound node in the primary selector group submenu.
    SelectOutboundNode {
        /// Selector group name.
        group: String,
        /// Target outbound node name.
        node: String,
    },
    /// Restart the managed proxy kernel from the tray.
    RestartKernel,
}

/// Pure-Rust procedural anti-aliased RGBA badge renderer for the system tray icon.
///
/// Produces `size * size * 4` RGBA bytes with distinct foreground and accent colors per [`TrayIconState`].
pub fn render_tray_icon_rgba(state: TrayIconState, size: u32) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }

    let (outer_rgb, inner_rgb) = match state {
        TrayIconState::Idle => ([115u8, 125, 140], [215u8, 222, 232]),
        TrayIconState::SystemProxy => ([16u8, 163, 127], [224u8, 252, 244]),
        TrayIconState::Tun => ([59u8, 130, 246], [224u8, 240, 255]),
    };

    let dim = size as usize;
    let mut rgba = vec![0u8; dim * dim * 4];
    let center = (size as f32 - 1.0) * 0.5;
    let outer_radius = (size as f32) * 0.43;
    let inner_radius = (size as f32) * 0.17;

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            let outer_cov = (outer_radius + 0.5 - dist).clamp(0.0, 1.0);
            if outer_cov <= 0.0 {
                continue;
            }

            let inner_cov = (inner_radius + 0.5 - dist).clamp(0.0, 1.0);
            let r = lerp_channel(outer_rgb[0], inner_rgb[0], inner_cov);
            let g = lerp_channel(outer_rgb[1], inner_rgb[1], inner_cov);
            let b = lerp_channel(outer_rgb[2], inner_rgb[2], inner_cov);
            let a = (outer_cov * 255.0).round() as u8;

            let idx = ((y as usize) * dim + (x as usize)) * 4;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    }

    rgba
}

fn lerp_channel(a: u8, b: u8, t: f32) -> u8 {
    let mixed = (a as f32) * (1.0 - t) + (b as f32) * t;
    mixed.round().clamp(0.0, 255.0) as u8
}

/// Platform-independent tray backend interface.
pub trait TrayBackend: Send {
    /// Updates the tray icon and core context menu to reflect `state`.
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError>;

    /// Updates optional dynamic tray submenus (Profiles, Primary Outbound, Restart Kernel).
    fn update_dynamic_menu(&mut self, _menu: &TrayDynamicMenu) -> Result<(), SysError> {
        Ok(())
    }
}

/// Headless in-memory [`TrayBackend`] recording state transitions and injecting test actions.
#[derive(Debug)]
pub struct HeadlessTrayBackend {
    history: Vec<TrayMenuState>,
    dynamic_history: Vec<TrayDynamicMenu>,
    action_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
}

impl HeadlessTrayBackend {
    /// Creates a headless tray backend together with the receiving end of its action channel.
    pub fn new() -> (Self, mpsc::UnboundedReceiver<TrayAction>) {
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        (Self::with_sender(action_tx), action_rx)
    }

    /// Creates a headless tray backend forwarding injected actions into `action_tx`.
    pub fn with_sender(action_tx: mpsc::UnboundedSender<TrayAction>) -> Self {
        Self {
            history: Vec::new(),
            dynamic_history: Vec::new(),
            action_tx,
            rich_tx: None,
        }
    }

    /// Creates a headless tray backend forwarding both legacy and rich dynamic actions.
    pub fn with_rich_sender(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: mpsc::UnboundedSender<TrayRichAction>,
    ) -> Self {
        Self {
            history: Vec::new(),
            dynamic_history: Vec::new(),
            action_tx,
            rich_tx: Some(rich_tx),
        }
    }

    /// Injects a simulated user [`TrayAction`] into the action receiver channel.
    pub fn emit_action(&self, action: TrayAction) -> Result<(), SysError> {
        if let Some(rich_tx) = self.rich_tx.as_ref() {
            let _ = rich_tx.send(TrayRichAction::Basic(action.clone()));
        }
        self.action_tx
            .send(action)
            .map_err(|_| SysError::Tray("tray action receiver dropped".into()))
    }

    /// Injects a simulated rich [`TrayRichAction`] into the rich receiver channel (if attached).
    pub fn emit_rich_action(&self, action: TrayRichAction) -> Result<(), SysError> {
        if let TrayRichAction::Basic(ref basic) = action {
            let _ = self.action_tx.send(basic.clone());
        }
        self.rich_tx
            .as_ref()
            .ok_or_else(|| SysError::Tray("rich tray action sender not configured".into()))?
            .send(action)
            .map_err(|_| SysError::Tray("rich tray action receiver dropped".into()))
    }

    /// Returns all [`TrayMenuState`] snapshots passed to [`TrayBackend::update_state`].
    pub fn history(&self) -> &[TrayMenuState] {
        &self.history
    }

    /// Returns the most recently applied [`TrayMenuState`], if any.
    pub fn latest_state(&self) -> Option<&TrayMenuState> {
        self.history.last()
    }

    /// Returns all [`TrayDynamicMenu`] snapshots passed to [`TrayBackend::update_dynamic_menu`].
    pub fn dynamic_menu_history(&self) -> &[TrayDynamicMenu] {
        &self.dynamic_history
    }

    /// Returns the most recently applied [`TrayDynamicMenu`], if any.
    pub fn latest_dynamic_menu(&self) -> Option<&TrayDynamicMenu> {
        self.dynamic_history.last()
    }
}

impl TrayBackend for HeadlessTrayBackend {
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        self.history.push(state.clone());
        Ok(())
    }

    fn update_dynamic_menu(&mut self, menu: &TrayDynamicMenu) -> Result<(), SysError> {
        self.dynamic_history.push(menu.clone());
        Ok(())
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub use crate::platform::tray::NativeTray;

#[cfg(target_os = "linux")]
pub use crate::platform::tray::LinuxKsniTray;

/// Constructs the default platform tray backend, falling back to [`HeadlessTrayBackend`]
/// when the native desktop tray service (such as Linux session D-Bus) is unavailable.
pub fn create_platform_tray(action_tx: mpsc::UnboundedSender<TrayAction>) -> Box<dyn TrayBackend> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        match NativeTray::new(action_tx.clone()) {
            Ok(tray) => Box::new(tray),
            Err(err) => {
                tracing::warn!(error = %err, "native tray unavailable; falling back to headless tray");
                Box::new(HeadlessTrayBackend::with_sender(action_tx))
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        match LinuxKsniTray::try_new(action_tx.clone()) {
            Ok(tray) => Box::new(tray),
            Err(err) => {
                tracing::warn!(error = %err, "StatusNotifierItem D-Bus unavailable; falling back to headless tray");
                Box::new(HeadlessTrayBackend::with_sender(action_tx))
            }
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Box::new(HeadlessTrayBackend::with_sender(action_tx))
    }
}

/// Constructs the default platform tray backend emitting both legacy [`TrayAction`] and rich
/// [`TrayRichAction`] events for dynamic Profiles/Outbound submenus and Restart Kernel.
pub fn create_platform_tray_with_rich_actions(
    action_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: mpsc::UnboundedSender<TrayRichAction>,
) -> Box<dyn TrayBackend> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        match NativeTray::new_with_rich_actions(action_tx.clone(), rich_tx.clone()) {
            Ok(tray) => Box::new(tray),
            Err(err) => {
                tracing::warn!(error = %err, "native tray unavailable; falling back to headless tray");
                Box::new(HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx))
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        match LinuxKsniTray::try_new_with_rich_actions(action_tx.clone(), rich_tx.clone()) {
            Ok(tray) => Box::new(tray),
            Err(err) => {
                tracing::warn!(error = %err, "StatusNotifierItem D-Bus unavailable; falling back to headless tray");
                Box::new(HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx))
            }
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Box::new(HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_tray_icon_rgba_produces_distinct_valid_buffers_for_all_states() {
        let idle = render_tray_icon_rgba(TrayIconState::Idle, 32);
        let sys_proxy = render_tray_icon_rgba(TrayIconState::SystemProxy, 32);
        let tun = render_tray_icon_rgba(TrayIconState::Tun, 32);

        assert_eq!(idle.len(), 32 * 32 * 4);
        assert_eq!(sys_proxy.len(), 32 * 32 * 4);
        assert_eq!(tun.len(), 32 * 32 * 4);

        assert_ne!(idle, sys_proxy);
        assert_ne!(sys_proxy, tun);
        assert_ne!(idle, tun);

        let center_alpha_idx = (16 * 32 + 16) * 4 + 3;
        assert_eq!(idle[center_alpha_idx], 255);
        assert_eq!(sys_proxy[center_alpha_idx], 255);
        assert_eq!(tun[center_alpha_idx], 255);
        assert_eq!(idle[3], 0);

        assert!(render_tray_icon_rgba(TrayIconState::Idle, 0).is_empty());
    }

    #[tokio::test]
    async fn headless_tray_backend_records_states_dynamic_menus_and_emits_actions() {
        let (action_tx, mut rx) = mpsc::unbounded_channel();
        let (rich_tx, mut rich_rx) = mpsc::unbounded_channel();
        let mut backend = HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx);

        let state1 = TrayMenuState {
            window_visible: true,
            proxy_mode: "rule".into(),
            system_proxy_enabled: true,
            tun_enabled: false,
            ..Default::default()
        };
        assert_eq!(state1.icon_state(), TrayIconState::SystemProxy);
        backend.update_state(&state1).unwrap();

        let state2 = TrayMenuState {
            window_visible: false,
            proxy_mode: "global".into(),
            system_proxy_enabled: true,
            tun_enabled: true,
            ..Default::default()
        };
        assert_eq!(state2.icon_state(), TrayIconState::Tun);
        backend.update_state(&state2).unwrap();

        let dynamic = TrayDynamicMenu {
            profiles: vec![TrayProfileItem {
                id: "p1".into(),
                name: "Work".into(),
                active: true,
            }],
            primary_group: Some(TrayOutboundGroup {
                name: "Proxy".into(),
                selected: Some("JP-01".into()),
                nodes: vec![TrayOutboundNodeItem {
                    name: "JP-01".into(),
                    delay_ms: Some(42),
                    active: true,
                }],
            }),
            show_restart_kernel: true,
            ..Default::default()
        };
        backend.update_dynamic_menu(&dynamic).unwrap();

        assert_eq!(backend.history(), &[state1, state2.clone()]);
        assert_eq!(backend.latest_state(), Some(&state2));
        assert_eq!(backend.latest_dynamic_menu(), Some(&dynamic));

        backend.emit_action(TrayAction::ToggleWindow).unwrap();
        backend
            .emit_rich_action(TrayRichAction::SelectProfile("p1".into()))
            .unwrap();
        backend
            .emit_rich_action(TrayRichAction::RestartKernel)
            .unwrap();

        assert_eq!(rx.recv().await.unwrap(), TrayAction::ToggleWindow);
        assert_eq!(
            rich_rx.recv().await.unwrap(),
            TrayRichAction::Basic(TrayAction::ToggleWindow)
        );
        assert_eq!(
            rich_rx.recv().await.unwrap(),
            TrayRichAction::SelectProfile("p1".into())
        );
        assert_eq!(rich_rx.recv().await.unwrap(), TrayRichAction::RestartKernel);
    }

    #[test]
    fn tray_menu_state_derives_idle_when_no_takeover_enabled() {
        let state = TrayMenuState {
            window_visible: true,
            proxy_mode: "rule".into(),
            system_proxy_enabled: false,
            tun_enabled: false,
            ..Default::default()
        };
        assert_eq!(state.icon_state(), TrayIconState::Idle);
        assert_eq!(state.active_mode_label(), "Mode: Rule");
    }

    #[test]
    fn tray_menu_labels_round_trip_and_resolve_active_mode() {
        let labels = TrayMenuLabels {
            show_window: "显示 Verve".into(),
            hide_window: "隐藏 Verve".into(),
            mode_rule: "模式：规则".into(),
            mode_global: "模式：全局".into(),
            mode_direct: "模式：直连".into(),
            system_proxy: "系统代理".into(),
            tun_mode: "TUN 模式".into(),
            quit: "退出".into(),
        };
        let state = TrayMenuState {
            window_visible: true,
            proxy_mode: "global".into(),
            system_proxy_enabled: false,
            tun_enabled: true,
            labels,
        };
        assert_eq!(state.active_mode_label(), "模式：全局");
        let json = serde_json::to_string(&state).unwrap();
        let decoded: TrayMenuState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, state);
    }
}
