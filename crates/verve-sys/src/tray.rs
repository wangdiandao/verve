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
    /// The kernel stopped with an error.
    Error,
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
    /// Whether the kernel is down because of an error (shown with the error icon).
    #[serde(default)]
    pub kernel_error: bool,
    /// Localized labels rendered into the OS tray context menu.
    #[serde(default)]
    pub labels: TrayMenuLabels,
}

impl TrayMenuState {
    /// Derives the corresponding [`TrayIconState`] from the active proxy/TUN flags.
    pub fn icon_state(&self) -> TrayIconState {
        if self.kernel_error {
            TrayIconState::Error
        } else if self.tun_enabled {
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

/// One entry of the tray's `More` submenu, mapped to a [`TrayRichAction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMoreItem {
    /// Action emitted when the entry is clicked.
    pub action: TrayRichAction,
    /// Localized label.
    pub label: String,
    /// Whether the entry can be clicked (for example `false` without a remote active profile).
    pub enabled: bool,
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
    /// Localized label of the `More` submenu.
    pub more_label: String,
    /// Entries of the `More` submenu (hidden when empty).
    pub more: Vec<TrayMoreItem>,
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
            more_label: "More".into(),
            more: Vec::new(),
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
    /// Close every active connection.
    CloseAllConnections,
    /// Copy the terminal proxy environment command for the platform's default shell.
    CopyTerminalProxyCommand,
    /// Open Verve's data directory in the file manager.
    OpenDataDir,
    /// Open Verve's logs directory in the file manager.
    OpenLogsDir,
    /// Update the active remote profile from its subscription URL.
    UpdateActiveProfile,
    /// Update every remote profile.
    UpdateAllProfiles,
}

/// Pure-Rust procedural anti-aliased RGBA badge renderer for the system tray icon.
///
/// Produces `size * size * 4` RGBA bytes with distinct foreground and accent colors per [`TrayIconState`].
///
/// The glyph follows the Concept C app icon (`assets/verve-icon.svg`): a rounded square with a
/// rounded-cap `V` and a centered apex dot above the inner valley.
/// - `Idle`: muted sage-neutral (`#73796D`) with soft sage-white glyph (`#F7FAF2`)
/// - `SystemProxy`: Concept C Sage `primaryContainer` (`#B8F397`) with `onPrimaryContainer` (`#092100`)
/// - `Tun`: Concept C Sage `tertiary` (`#1E656B`) with `onTertiary` (`#FFFFFF`)
/// - `Error`: Concept C M3 `error` (`#BA1A1A`) with `onError` (`#FFFFFF`)
pub fn render_tray_icon_rgba(state: TrayIconState, size: u32) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }

    let (background, glyph): ([u8; 3], [u8; 3]) = match state {
        TrayIconState::Idle => ([115, 121, 109], [247, 250, 242]),
        TrayIconState::SystemProxy => ([184, 243, 151], [9, 33, 0]),
        TrayIconState::Tun => ([30, 101, 107], [255, 255, 255]),
        TrayIconState::Error => ([186, 26, 26], [255, 255, 255]),
    };

    let s = size as f32;
    let dim = size as usize;
    let mut rgba = vec![0u8; dim * dim * 4];

    // Proportions match `assets/verve-icon.svg` (256x256 viewBox):
    // - Rounded square: inset 12, width 232, rx 76
    // - V stroke: (62, 76) -> (128, 190) -> (194, 76), stroke-width 24 (half-width 12)
    // - Apex dot: center (128, 86), radius 21
    let inset = s * (12.0 / 256.0);
    let radius = s * (76.0 / 256.0);
    let half = s * 0.5 - inset;
    let stroke_radius = s * (12.0 / 256.0);
    let (left, right, bottom) = (
        (s * (62.0 / 256.0), s * (76.0 / 256.0)),
        (s * (194.0 / 256.0), s * (76.0 / 256.0)),
        (s * 0.5, s * (190.0 / 256.0)),
    );
    let dot_center = (s * 0.5, s * (86.0 / 256.0));
    let dot_radius = s * (21.0 / 256.0);

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            // Signed distance to the rounded square.
            let qx = (px - s * 0.5).abs() - (half - radius);
            let qy = (py - s * 0.5).abs() - (half - radius);
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
            let dist = outside + qx.max(qy).min(0.0) - radius;
            let cover = (0.5 - dist).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let stroke_sd = segment_distance((px, py), left, bottom).min(segment_distance(
                (px, py),
                right,
                bottom,
            )) - stroke_radius;
            let dot_sd = point_distance((px, py), dot_center) - dot_radius;
            let glyph_cover = (0.5 - stroke_sd.min(dot_sd)).clamp(0.0, 1.0);

            let idx = ((y as usize) * dim + (x as usize)) * 4;
            rgba[idx] = lerp_channel(background[0], glyph[0], glyph_cover);
            rgba[idx + 1] = lerp_channel(background[1], glyph[1], glyph_cover);
            rgba[idx + 2] = lerp_channel(background[2], glyph[2], glyph_cover);
            rgba[idx + 3] = (cover * 255.0).round() as u8;
        }
    }

    rgba
}

/// Renders a monochrome alpha-mask template icon (transparent background with opaque `V` glyph
/// and apex dot) suitable for macOS `NSImage.isTemplate = true` so the menu bar automatically
/// adapts the icon to Light and Dark appearances.
pub fn render_tray_template_icon_rgba(size: u32) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }

    let s = size as f32;
    let dim = size as usize;
    let mut rgba = vec![0u8; dim * dim * 4];

    // Slightly bolder stroke so the silhouette stays crisp in macOS menu bar at 1x/2x Retina.
    let stroke_radius = s * (16.0 / 256.0);
    let (left, right, bottom) = (
        (s * (46.0 / 256.0), s * (62.0 / 256.0)),
        (s * (210.0 / 256.0), s * (62.0 / 256.0)),
        (s * 0.5, s * (206.0 / 256.0)),
    );
    let dot_center = (s * 0.5, s * (76.0 / 256.0));
    let dot_radius = s * (25.0 / 256.0);

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let stroke_sd = segment_distance((px, py), left, bottom).min(segment_distance(
                (px, py),
                right,
                bottom,
            )) - stroke_radius;
            let dot_sd = point_distance((px, py), dot_center) - dot_radius;
            let alpha = (0.5 - stroke_sd.min(dot_sd)).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let idx = ((y as usize) * dim + (x as usize)) * 4;
            // Pure black RGB + anti-aliased alpha: macOS template rendering uses alpha only.
            rgba[idx] = 0;
            rgba[idx + 1] = 0;
            rgba[idx + 2] = 0;
            rgba[idx + 3] = (alpha * 255.0).round() as u8;
        }
    }

    rgba
}

fn point_distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (a.0 - b.0, a.1 - b.1);
    (dx * dx + dy * dy).sqrt()
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let (apx, apy) = (p.0 - a.0, p.1 - a.1);
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 0.0 {
        ((apx * abx + apy * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dy) = (apx - abx * t, apy - aby * t);
    (dx * dx + dy * dy).sqrt()
}

fn lerp_channel(a: u8, b: u8, t: f32) -> u8 {
    let mixed = (a as f32) * (1.0 - t) + (b as f32) * t;
    mixed.round().clamp(0.0, 255.0) as u8
}

/// Platform-independent tray backend interface.
pub trait TrayBackend: Send {
    /// Updates the tray icon and core context menu to reflect `state`.
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError>;

    /// Updates optional dynamic tray submenus (Profiles, Primary Outbound, More).
    fn update_dynamic_menu(&mut self, _menu: &TrayDynamicMenu) -> Result<(), SysError> {
        Ok(())
    }

    /// Updates the extra tooltip line (for example the current up/down speed) shown below the
    /// mode summary. Cheap: it never rebuilds the context menu.
    fn update_tooltip_detail(&mut self, _detail: &str) -> Result<(), SysError> {
        Ok(())
    }

    /// Returns `true` when this backend renders a real OS system tray icon, or `false` for
    /// headless fallback backends such as [`HeadlessTrayBackend`].
    ///
    /// Desktop bootstrap checks this so `silent_start` falls back to opening the main window when
    /// no native tray icon can be registered (preventing an unreachable ghost process).
    fn is_native(&self) -> bool {
        true
    }
}

/// Headless in-memory [`TrayBackend`] recording state transitions and injecting test actions.
#[derive(Debug)]
pub struct HeadlessTrayBackend {
    history: Vec<TrayMenuState>,
    dynamic_history: Vec<TrayDynamicMenu>,
    tooltip_details: Vec<String>,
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
            tooltip_details: Vec::new(),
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
            tooltip_details: Vec::new(),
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

    /// Returns every tooltip detail line passed to [`TrayBackend::update_tooltip_detail`].
    pub fn tooltip_details(&self) -> &[String] {
        &self.tooltip_details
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

    fn update_tooltip_detail(&mut self, detail: &str) -> Result<(), SysError> {
        self.tooltip_details.push(detail.to_owned());
        Ok(())
    }

    fn is_native(&self) -> bool {
        false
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
        let error = render_tray_icon_rgba(TrayIconState::Error, 32);
        assert_ne!(error, idle);
        assert_ne!(error, tun);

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

        // Verify Concept C Sage SystemProxy badge renders the V vertex, apex dot, and sage valley.
        let pixel = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
            let i = (y * 32 + x) * 4;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        assert_eq!(pixel(&sys_proxy, 16, 10), [9, 33, 0, 255]); // apex dot (#092100)
        assert_eq!(pixel(&sys_proxy, 16, 23), [9, 33, 0, 255]); // V bottom apex (#092100)
        assert_eq!(pixel(&sys_proxy, 16, 16), [184, 243, 151, 255]); // Sage valley (#B8F397)
    }

    #[tokio::test]
    async fn headless_tray_backend_records_states_dynamic_menus_and_emits_actions() {
        let (action_tx, mut rx) = mpsc::unbounded_channel();
        let (rich_tx, mut rich_rx) = mpsc::unbounded_channel();
        let mut backend = HeadlessTrayBackend::with_rich_sender(action_tx, rich_tx);
        assert!(
            !backend.is_native(),
            "headless fallback tray must report is_native() == false"
        );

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
    fn kernel_error_takes_priority_over_takeover_icons() {
        let state = TrayMenuState {
            tun_enabled: true,
            system_proxy_enabled: true,
            kernel_error: true,
            ..Default::default()
        };
        assert_eq!(state.icon_state(), TrayIconState::Error);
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
            kernel_error: false,
            labels,
        };
        assert_eq!(state.active_mode_label(), "模式：全局");
        let json = serde_json::to_string(&state).unwrap();
        let decoded: TrayMenuState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, state);
    }
}
