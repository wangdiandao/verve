//! Cross-platform system tray adapter, dynamic submenus, procedural RGBA icon renderer,
//! and headless test backend.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::SysError;

/// Maximum profiles rendered in the native tray submenu before showing a truncation indicator.
pub const MAX_TRAY_PROFILES: usize = 30;
/// Maximum selector groups rendered in the native tray menu before showing a truncation indicator.
pub const MAX_TRAY_GROUPS: usize = 16;
/// Hard ceiling on total dynamic tray menu items (headers, entries, and omission indicators) to
/// keep Win32 `HMENU` handle usage well below the per-process USER object limit.
pub const MAX_TRAY_TOTAL_DYNAMIC_ITEMS: usize = 400;
/// Maximum outbound nodes rendered per group when multiple selector groups are shown.
pub const MAX_TRAY_NODES_PER_GROUP: usize = 40;
/// Maximum outbound nodes rendered when only a single selector group is shown.
pub const MAX_TRAY_NODES_SINGLE_GROUP: usize = 50;
/// Preferred minimum outbound nodes per group under normal tray menu overhead.
pub const MIN_TRAY_NODES_PER_GROUP: usize = 15;
/// Number of recent dynamic menu generations retained so clicks on an already-open popup menu
/// never mis-dispatch after a background menu rebuild.
pub const RETAINED_MENU_GENERATIONS: usize = 16;
/// Default minimum interval between two left-click tray toggle actions (prevents double-click
/// window open/close flicker).
pub const TRAY_LEFT_CLICK_DEBOUNCE: Duration = Duration::from_millis(350);
/// Upper clamp for OS-reported double-click intervals (such as Windows `GetDoubleClickTime`).
pub const TRAY_LEFT_CLICK_DEBOUNCE_MAX: Duration = Duration::from_millis(400);
/// Minimum floor when clamping an OS-reported double-click interval.
const TRAY_LEFT_CLICK_DEBOUNCE_MIN: Duration = Duration::from_millis(200);

/// Resolves the effective left-click debounce window from an optional OS double-click time in
/// milliseconds (for example Windows `GetDoubleClickTime()`), falling back to
/// [`TRAY_LEFT_CLICK_DEBOUNCE`] (350 ms) and clamping OS values to `200..=400 ms`.
#[must_use]
pub fn resolve_left_click_debounce(os_double_click_ms: Option<u32>) -> Duration {
    match os_double_click_ms {
        Some(ms) if ms > 0 => Duration::from_millis(u64::from(ms))
            .clamp(TRAY_LEFT_CLICK_DEBOUNCE_MIN, TRAY_LEFT_CLICK_DEBOUNCE_MAX),
        _ => TRAY_LEFT_CLICK_DEBOUNCE,
    }
}

/// Leading-edge debouncer suppressing rapid duplicate left-clicks (double-click flicker) on the
/// system tray icon.
#[derive(Debug, Clone)]
pub struct LeftClickDebouncer {
    min_interval: Duration,
    last_accepted: Option<Instant>,
}

impl LeftClickDebouncer {
    /// Creates a debouncer requiring at least `min_interval` between accepted clicks.
    #[must_use]
    pub const fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_accepted: None,
        }
    }

    /// Returns the configured minimum interval between accepted clicks.
    #[must_use]
    pub const fn min_interval(&self) -> Duration {
        self.min_interval
    }

    /// Returns `true` if a click at `now` should be dispatched, recording `now` as the latest
    /// accepted click; returns `false` when `now` falls within the debounce window of the
    /// previous accepted click.
    pub fn allow_at(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_accepted
            && now.saturating_duration_since(prev) < self.min_interval
        {
            return false;
        }
        self.last_accepted = Some(now);
        true
    }

    /// Convenience wrapper invoking [`Self::allow_at`] with [`Instant::now`].
    pub fn allow_now(&mut self) -> bool {
        self.allow_at(Instant::now())
    }
}

/// Selects at most `limit` item indices from `items`, always preserving the first active item
/// (replacing the last slot when the active item falls past `limit`), and returns
/// `(selected_indices, omitted_count)`.
#[must_use]
pub fn bounded_tray_indices<T>(
    items: &[T],
    limit: usize,
    is_active: impl Fn(&T) -> bool,
) -> (Vec<usize>, usize) {
    if limit == 0 {
        return (Vec::new(), items.len());
    }
    if items.len() <= limit {
        return ((0..items.len()).collect(), 0);
    }
    let mut indices: Vec<usize> = (0..limit).collect();
    if let Some(active_idx) = items.iter().position(is_active)
        && active_idx >= limit
        && !indices.is_empty()
    {
        let last = indices.len() - 1;
        indices[last] = active_idx;
    }
    let omitted = items.len().saturating_sub(indices.len());
    (indices, omitted)
}

/// Computes the adaptive per-group node cap so total rendered dynamic tray items stay strictly
/// within [`MAX_TRAY_TOTAL_DYNAMIC_ITEMS`] (400).
///
/// - `0` groups → `0`
/// - `1` group → up to [`MAX_TRAY_NODES_SINGLE_GROUP`] (50) within remaining budget
/// - `2..=MAX_TRAY_GROUPS` groups → evenly shares the remaining budget, clamped to
///   [`MIN_TRAY_NODES_PER_GROUP`]..=[`MAX_TRAY_NODES_PER_GROUP`] (`15..=40`) whenever the
///   remaining budget permits (never exceeding `remaining / clamped_groups` so the 400-item
///   hard ceiling holds even under extreme inputs).
#[must_use]
pub fn adaptive_tray_nodes_per_group(group_count: usize, reserved_items: usize) -> usize {
    if group_count == 0 {
        return 0;
    }
    let clamped_groups = group_count.min(MAX_TRAY_GROUPS);
    let remaining = MAX_TRAY_TOTAL_DYNAMIC_ITEMS.saturating_sub(reserved_items);
    let share = remaining / clamped_groups;
    if clamped_groups == 1 {
        share.min(MAX_TRAY_NODES_SINGLE_GROUP)
    } else if share >= MIN_TRAY_NODES_PER_GROUP {
        share.min(MAX_TRAY_NODES_PER_GROUP)
    } else {
        share
    }
}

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
    /// Stable page identifier reported by the visible window.
    #[serde(default)]
    pub active_page: Option<String>,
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

/// Selector group rendered as a dynamic tray submenu for one-click node switching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayOutboundGroup {
    /// Selector group name (for example `"Proxy"` or `"节点选择"`).
    pub name: String,
    /// Currently active outbound node name, if any.
    pub selected: Option<String>,
    /// Candidate nodes within this group.
    pub nodes: Vec<TrayOutboundNodeItem>,
    /// Number of additional nodes omitted before constructing this group snapshot.
    #[serde(default)]
    pub omitted_nodes: usize,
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

fn default_proxies_label() -> String {
    "Proxy Nodes".into()
}

fn default_omitted_label_template() -> String {
    "… (+{count} more)".into()
}

fn default_copy_terminal_proxy_label() -> String {
    "Copy Terminal Proxy Command".into()
}

/// Optional dynamic tray menu sections (Profiles submenu, Outbound selector submenus, promoted
/// top-level quick actions, and More submenu).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayDynamicMenu {
    /// Localized label for the page navigation submenu.
    pub pages_label: String,
    /// Registered page identifiers and localized menu labels, in display order.
    pub pages: Vec<(String, String)>,
    /// Profiles listed inside the `Profiles` submenu (hidden when empty).
    pub profiles: Vec<TrayProfileItem>,
    /// Number of additional profiles omitted beyond [`MAX_TRAY_PROFILES`].
    pub omitted_profiles: usize,
    /// Visible outbound selector groups rendered in the tray menu (hidden when empty).
    ///
    /// - 1 group: rendered directly as a top-level submenu.
    /// - 2+ groups: grouped inside a single top-level [`Self::proxies_label`] submenu.
    pub outbound_groups: Vec<TrayOutboundGroup>,
    /// Number of additional selector groups omitted beyond [`MAX_TRAY_GROUPS`].
    pub omitted_groups: usize,
    /// Localized label for the `Profiles` submenu.
    pub profiles_label: String,
    /// Localized label for the `GLOBAL` / single outbound submenu fallback.
    pub outbound_label: String,
    /// Localized label for the multi-group parent `Proxy Nodes` submenu.
    pub proxies_label: String,
    /// Localized format template for omitted-item notes (`"{count}"` placeholder).
    pub omitted_label_template: String,
    /// Localized label for the top-level `Copy Terminal Proxy Command` item.
    pub copy_terminal_proxy_label: String,
    /// Whether to display `Copy Terminal Proxy Command` at the top level above `More`.
    pub show_copy_terminal_proxy: bool,
    /// Localized label for the `Restart Kernel` item.
    pub restart_kernel_label: String,
    /// Whether to display the `Restart Kernel` item at the top level above `More`.
    pub show_restart_kernel: bool,
    /// Localized label of the `More` submenu.
    pub more_label: String,
    /// Entries of the `More` submenu (hidden when empty).
    pub more: Vec<TrayMoreItem>,
}

impl Default for TrayDynamicMenu {
    fn default() -> Self {
        Self {
            pages_label: "Go to".into(),
            pages: Vec::new(),
            profiles: Vec::new(),
            omitted_profiles: 0,
            outbound_groups: Vec::new(),
            omitted_groups: 0,
            profiles_label: "Profiles".into(),
            outbound_label: "Outbound".into(),
            proxies_label: default_proxies_label(),
            omitted_label_template: default_omitted_label_template(),
            copy_terminal_proxy_label: default_copy_terminal_proxy_label(),
            show_copy_terminal_proxy: false,
            restart_kernel_label: "Restart Kernel".into(),
            show_restart_kernel: false,
            more_label: "More".into(),
            more: Vec::new(),
        }
    }
}

impl TrayDynamicMenu {
    /// Returns the first (primary) outbound selector group, if any.
    #[must_use]
    pub fn primary_group(&self) -> Option<&TrayOutboundGroup> {
        self.outbound_groups.first()
    }

    /// Formats the disabled truncation indicator label for `count` omitted entries.
    #[must_use]
    pub fn format_omitted_label(&self, count: usize) -> String {
        let template = if self.omitted_label_template.trim().is_empty() {
            "… (+{count} more)"
        } else {
            self.omitted_label_template.as_str()
        };
        template.replace("{count}", &count.to_string())
    }

    /// Computes the exact number of dynamic menu items (headers, entries, and omission notes)
    /// represented by this menu snapshot.
    #[must_use]
    pub fn total_dynamic_items(&self) -> usize {
        let mut total = self.pages.len() + usize::from(!self.pages.is_empty());
        if !self.profiles.is_empty() {
            total += 1 + self.profiles.len() + usize::from(self.omitted_profiles > 0);
        }
        let non_empty_groups: Vec<&TrayOutboundGroup> = self
            .outbound_groups
            .iter()
            .filter(|g| !g.nodes.is_empty())
            .collect();
        match non_empty_groups.len() {
            0 => {}
            1 => {
                let g = non_empty_groups[0];
                total += 1 + g.nodes.len() + usize::from(g.omitted_nodes > 0);
            }
            _ => {
                total += 1; // parent Proxy Nodes submenu
                for g in &non_empty_groups {
                    total += 1 + g.nodes.len() + usize::from(g.omitted_nodes > 0);
                }
                if self.omitted_groups > 0 {
                    total += 1;
                }
            }
        }
        total += usize::from(self.show_copy_terminal_proxy);
        total += usize::from(self.show_restart_kernel);
        if !self.more.is_empty() {
            total += 1 + self.more.len();
        }
        total
    }
}

/// User actions emitted by tray clicks and core tray context menu items.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrayAction {
    /// Toggle main application window visibility (activates occluded windows instead of hiding).
    ToggleWindow,
    /// Show and focus the main application window.
    ShowWindow,
    /// Explicitly hide the main application window to the system tray.
    HideWindow,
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
    /// Focus the main window and navigate to a registered page.
    OpenPage(String),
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
            outbound_groups: vec![TrayOutboundGroup {
                name: "Proxy".into(),
                selected: Some("JP-01".into()),
                nodes: vec![TrayOutboundNodeItem {
                    name: "JP-01".into(),
                    delay_ms: Some(42),
                    active: true,
                }],
                omitted_nodes: 0,
            }],
            show_copy_terminal_proxy: true,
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
            active_page: Some("settings".into()),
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

    #[test]
    fn tray_quota_constants_and_adaptive_caps_respect_400_item_ceiling() {
        assert_eq!(RETAINED_MENU_GENERATIONS, 16);
        assert_eq!(MAX_TRAY_GROUPS, 16);
        assert_eq!(MAX_TRAY_TOTAL_DYNAMIC_ITEMS, 400);
        assert_eq!(MAX_TRAY_NODES_PER_GROUP, 40);
        assert_eq!(MAX_TRAY_NODES_SINGLE_GROUP, 50);
        assert_eq!(MIN_TRAY_NODES_PER_GROUP, 15);

        assert_eq!(adaptive_tray_nodes_per_group(0, 0), 0);
        // 1 group gets full 50-node single-group cap.
        assert_eq!(adaptive_tray_nodes_per_group(1, 42), 50);
        // 5 groups get full 40-node multi-group cap (5 * 40 + 51 = 251 <= 400).
        let cap_5 = adaptive_tray_nodes_per_group(5, 51);
        assert_eq!(cap_5, 40);
        assert!(5 * cap_5 + 51 <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS);
        // 20 groups clamp to 16 and keep >= 15 nodes/group while staying <= 400 total.
        let cap_20 = adaptive_tray_nodes_per_group(20, 74);
        assert!((MIN_TRAY_NODES_PER_GROUP..=MAX_TRAY_NODES_PER_GROUP).contains(&cap_20));
        assert!(MAX_TRAY_GROUPS * cap_20 + 74 <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS);
    }

    #[test]
    fn left_click_debouncer_enforces_350ms_default_and_os_clamp() {
        assert_eq!(TRAY_LEFT_CLICK_DEBOUNCE, Duration::from_millis(350));
        assert_eq!(
            resolve_left_click_debounce(None),
            Duration::from_millis(350)
        );
        assert_eq!(
            resolve_left_click_debounce(Some(0)),
            Duration::from_millis(350)
        );
        assert_eq!(
            resolve_left_click_debounce(Some(500)),
            Duration::from_millis(400)
        );
        assert_eq!(
            resolve_left_click_debounce(Some(250)),
            Duration::from_millis(250)
        );
        assert_eq!(
            resolve_left_click_debounce(Some(50)),
            Duration::from_millis(200)
        );

        let mut debouncer = LeftClickDebouncer::new(TRAY_LEFT_CLICK_DEBOUNCE);
        let t0 = Instant::now();
        assert!(debouncer.allow_at(t0), "first click must be accepted");
        assert!(
            !debouncer.allow_at(t0 + Duration::from_millis(120)),
            "second click within 350ms must be suppressed"
        );
        assert!(
            !debouncer.allow_at(t0 + Duration::from_millis(349)),
            "click at 349ms must still be suppressed"
        );
        assert!(
            debouncer.allow_at(t0 + Duration::from_millis(350)),
            "click at >= 350ms must be accepted"
        );
        assert!(
            !debouncer.allow_at(t0 + Duration::from_millis(500)),
            "subsequent rapid click after accepted click must be suppressed"
        );
    }
}
