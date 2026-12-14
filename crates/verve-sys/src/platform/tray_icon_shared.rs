//! Shared `tray-icon` menu builder and event dispatcher for Windows and macOS native trays.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use tokio::sync::mpsc;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::SysError;
#[cfg(target_os = "macos")]
use crate::tray::render_tray_template_icon_rgba;
use crate::tray::{
    TrayAction, TrayDynamicMenu, TrayIconState, TrayMenuLabels, TrayMenuState, TrayRichAction,
    render_tray_icon_rgba,
};

const DEFAULT_ICON_SIZE: u32 = 32;
const ID_TOGGLE_WINDOW: &str = "verve.tray.toggle_window";
const ID_MODE_RULE: &str = "verve.tray.mode.rule";
const ID_MODE_GLOBAL: &str = "verve.tray.mode.global";
const ID_MODE_DIRECT: &str = "verve.tray.mode.direct";
const ID_SYSTEM_PROXY: &str = "verve.tray.system_proxy";
const ID_TUN: &str = "verve.tray.tun";
const ID_RESTART_KERNEL: &str = "verve.tray.restart_kernel";
const ID_QUIT: &str = "verve.tray.quit";

/// Windows `NOTIFYICONDATAW::szTip` holds 128 UTF-16 code units including the trailing NUL.
const TOOLTIP_MAX_UTF16_UNITS: usize = 127;
/// Maximum profiles rendered in the native tray submenu before showing a truncation indicator.
const MAX_TRAY_PROFILES: usize = 30;
/// Maximum outbound nodes rendered in the native tray submenu before showing a truncation indicator.
const MAX_TRAY_OUTBOUND_NODES: usize = 50;
/// Maximum character length for a single dynamic submenu label.
const MAX_TRAY_LABEL_CHARS: usize = 64;
/// Number of recent menu generations retained so clicks on an already-open popup menu never
/// mis-dispatch after a background menu rebuild.
const RETAINED_MENU_GENERATIONS: usize = 4;

struct ActionSink {
    basic_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
}

#[derive(Default)]
struct GenerationalDynamicMap {
    generations: VecDeque<(u64, HashMap<String, TrayRichAction>)>,
}

impl GenerationalDynamicMap {
    fn push(&mut self, generation: u64, map: HashMap<String, TrayRichAction>) {
        self.generations.push_back((generation, map));
        while self.generations.len() > RETAINED_MENU_GENERATIONS {
            self.generations.pop_front();
        }
    }

    fn get(&self, id: &str) -> Option<TrayRichAction> {
        for (_, map) in self.generations.iter().rev() {
            if let Some(action) = map.get(id) {
                return Some(action.clone());
            }
        }
        None
    }
}

static ACTIVE_SINKS: OnceLock<Mutex<Option<ActionSink>>> = OnceLock::new();
static DYNAMIC_ID_MAP: OnceLock<Mutex<GenerationalDynamicMap>> = OnceLock::new();
static MENU_GENERATION: AtomicU64 = AtomicU64::new(1);
static HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();

/// Computes an appropriate RGBA icon render size for the current display/DPI.
fn tray_icon_size() -> u32 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        // SAFETY: `GetSystemMetrics` is a pure read-only Win32 query.
        let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if metric > 0 {
            // Render at 2x the small-icon metric (clamped 32..=64) for crisp downsampling across DPIs.
            return ((metric as u32).saturating_mul(2)).clamp(32, 64);
        }
        DEFAULT_ICON_SIZE
    }
    #[cfg(not(windows))]
    {
        DEFAULT_ICON_SIZE
    }
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` when truncated.
fn truncate_label_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Formats a menu label safely for the target OS: truncates long dynamic strings and escapes
/// Win32 mnemonic `&` -> `&&` on Windows.
fn format_menu_label(raw: &str, truncate: bool) -> String {
    let base = if truncate {
        truncate_label_chars(raw, MAX_TRAY_LABEL_CHARS)
    } else {
        raw.to_owned()
    };
    #[cfg(windows)]
    {
        base.replace('&', "&&")
    }
    #[cfg(not(windows))]
    {
        base
    }
}

/// Truncates `text` to at most `max_units` UTF-16 code units without splitting surrogate pairs
/// (so emoji never overflow Win32 `NOTIFYICONDATAW::szTip[128]`).
pub(crate) fn truncate_tooltip_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let ch_units = ch.len_utf16();
        if units + ch_units > max_units {
            break;
        }
        out.push(ch);
        units += ch_units;
    }
    out
}

fn dispatch_basic(action: TrayAction) {
    if let Some(slot) = ACTIVE_SINKS.get() {
        let guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(sink) = guard.as_ref() {
            let _ = sink.basic_tx.send(action.clone());
            if let Some(rich_tx) = sink.rich_tx.as_ref() {
                let _ = rich_tx.send(TrayRichAction::Basic(action));
            }
        }
    }
}

fn dispatch_rich(action: TrayRichAction) {
    if let Some(slot) = ACTIVE_SINKS.get() {
        let guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(sink) = guard.as_ref() {
            if let TrayRichAction::Basic(ref basic) = action {
                let _ = sink.basic_tx.send(basic.clone());
            }
            if let Some(rich_tx) = sink.rich_tx.as_ref() {
                let _ = rich_tx.send(action);
            }
        }
    }
}

pub(crate) fn install_global_handlers(
    basic_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
) {
    let slot = ACTIVE_SINKS.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActionSink { basic_tx, rich_tx });

    let _ = DYNAMIC_ID_MAP.get_or_init(|| Mutex::new(GenerationalDynamicMap::default()));

    HANDLERS_INSTALLED.get_or_init(|| {
        MenuEvent::set_event_handler(Some(|event: MenuEvent| {
            let id = event.id().as_ref();
            let basic = match id {
                ID_TOGGLE_WINDOW => Some(TrayAction::ToggleWindow),
                ID_MODE_RULE => Some(TrayAction::SetProxyMode("rule".into())),
                ID_MODE_GLOBAL => Some(TrayAction::SetProxyMode("global".into())),
                ID_MODE_DIRECT => Some(TrayAction::SetProxyMode("direct".into())),
                ID_SYSTEM_PROXY => Some(TrayAction::ToggleSystemProxy),
                ID_TUN => Some(TrayAction::ToggleTun),
                ID_QUIT => Some(TrayAction::Quit),
                _ => None,
            };
            if let Some(action) = basic {
                dispatch_basic(action);
                return;
            }
            if id == ID_RESTART_KERNEL {
                dispatch_rich(TrayRichAction::RestartKernel);
                return;
            }
            if let Some(map_slot) = DYNAMIC_ID_MAP.get() {
                let action = map_slot.lock().unwrap_or_else(|p| p.into_inner()).get(id);
                if let Some(rich) = action {
                    dispatch_rich(rich);
                }
            }
        }));

        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                dispatch_basic(TrayAction::ToggleWindow);
            }
        }));
    });
}

fn build_icon_for_state(state: TrayIconState, size: u32) -> Result<(Icon, bool), SysError> {
    #[cfg(target_os = "macos")]
    {
        if state == TrayIconState::Idle {
            let icon = Icon::from_rgba(render_tray_template_icon_rgba(size), size, size)
                .map_err(|err| SysError::Tray(err.to_string()))?;
            return Ok((icon, true));
        }
    }
    let icon = Icon::from_rgba(render_tray_icon_rgba(state, size), size, size)
        .map_err(|err| SysError::Tray(err.to_string()))?;
    Ok((icon, false))
}

pub(crate) struct TrayObjects {
    tray_icon: TrayIcon,
    last_state: Option<TrayMenuState>,
    last_dynamic: TrayDynamicMenu,
    last_icon_state: TrayIconState,
    desired_icon_state: TrayIconState,
    last_tooltip: String,
    tooltip_detail: String,
}

pub(crate) fn build_tray_objects() -> Result<TrayObjects, SysError> {
    let initial_state = TrayMenuState {
        window_visible: false,
        proxy_mode: "rule".into(),
        system_proxy_enabled: false,
        tun_enabled: false,
        kernel_error: false,
        labels: TrayMenuLabels::default(),
    };
    let dynamic = TrayDynamicMenu::default();
    let menu = build_menu(&initial_state, &dynamic)?;

    let size = tray_icon_size();
    let (icon, is_template) = build_icon_for_state(TrayIconState::Idle, size)?;

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Verve")
        .with_menu_on_left_click(false);

    #[cfg(target_os = "macos")]
    {
        builder = if is_template {
            builder.with_icon_templated(icon)
        } else {
            builder.with_icon(icon)
        };
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = is_template;
        builder = builder.with_icon(icon);
    }

    let tray_icon = builder
        .build()
        .map_err(|err| SysError::Tray(err.to_string()))?;

    Ok(TrayObjects {
        tray_icon,
        last_state: None,
        last_dynamic: dynamic,
        last_icon_state: TrayIconState::Idle,
        desired_icon_state: TrayIconState::Idle,
        last_tooltip: "Verve".to_owned(),
        tooltip_detail: String::new(),
    })
}

/// Selects at most `limit` items, always preserving the active item (if any) when truncated.
fn bounded_indices<T>(
    items: &[T],
    limit: usize,
    is_active: impl Fn(&T) -> bool,
) -> (Vec<usize>, usize) {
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

fn build_menu(state: &TrayMenuState, dynamic: &TrayDynamicMenu) -> Result<Menu, SysError> {
    let toggle_label = if state.window_visible {
        format_menu_label(&state.labels.hide_window, false)
    } else {
        format_menu_label(&state.labels.show_window, false)
    };
    let toggle_window = MenuItem::with_id(ID_TOGGLE_WINDOW, toggle_label, true, None);
    let mode_rule = CheckMenuItem::with_id(
        ID_MODE_RULE,
        format_menu_label(&state.labels.mode_rule, false),
        true,
        state.proxy_mode.eq_ignore_ascii_case("rule"),
        None,
    );
    let mode_global = CheckMenuItem::with_id(
        ID_MODE_GLOBAL,
        format_menu_label(&state.labels.mode_global, false),
        true,
        state.proxy_mode.eq_ignore_ascii_case("global"),
        None,
    );
    let mode_direct = CheckMenuItem::with_id(
        ID_MODE_DIRECT,
        format_menu_label(&state.labels.mode_direct, false),
        true,
        state.proxy_mode.eq_ignore_ascii_case("direct"),
        None,
    );
    let system_proxy = CheckMenuItem::with_id(
        ID_SYSTEM_PROXY,
        format_menu_label(&state.labels.system_proxy, false),
        true,
        state.system_proxy_enabled,
        None,
    );
    let tun = CheckMenuItem::with_id(
        ID_TUN,
        format_menu_label(&state.labels.tun_mode, false),
        true,
        state.tun_enabled,
        None,
    );
    let quit = MenuItem::with_id(
        ID_QUIT,
        format_menu_label(&state.labels.quit, false),
        true,
        None,
    );

    let menu = Menu::new();
    menu.append_items(&[
        &toggle_window,
        &PredefinedMenuItem::separator(),
        &mode_rule,
        &mode_global,
        &mode_direct,
        &PredefinedMenuItem::separator(),
        &system_proxy,
        &tun,
    ])
    .map_err(|err| SysError::Tray(err.to_string()))?;

    let generation = MENU_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut next_dynamic_map: HashMap<String, TrayRichAction> = HashMap::new();
    let has_dynamic_sections = !dynamic.profiles.is_empty()
        || dynamic.primary_group.is_some()
        || dynamic.show_restart_kernel
        || !dynamic.more.is_empty();

    if has_dynamic_sections {
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if !dynamic.profiles.is_empty() {
        let profiles_submenu =
            Submenu::new(format_menu_label(&dynamic.profiles_label, false), true);
        let (indices, omitted) =
            bounded_indices(&dynamic.profiles, MAX_TRAY_PROFILES, |p| p.active);
        for (slot, idx) in indices.into_iter().enumerate() {
            let profile = &dynamic.profiles[idx];
            let item_id = format!("verve.tray.g{generation}.profile.{slot}");
            next_dynamic_map.insert(
                item_id.clone(),
                TrayRichAction::SelectProfile(profile.id.clone()),
            );
            let item = CheckMenuItem::with_id(
                item_id,
                format_menu_label(&profile.name, true),
                true,
                profile.active,
                None,
            );
            profiles_submenu
                .append(&item)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        if omitted > 0 {
            let more_note = MenuItem::new(format!("… (+{omitted} more)"), false, None);
            profiles_submenu
                .append(&more_note)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&profiles_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if let Some(group) = dynamic.primary_group.as_ref()
        && !group.nodes.is_empty()
    {
        let label = match group.selected.as_deref() {
            Some(sel) if !sel.is_empty() => format!(
                "{}: {}",
                format_menu_label(&dynamic.outbound_label, false),
                format_menu_label(sel, true)
            ),
            _ => format_menu_label(&dynamic.outbound_label, false),
        };
        let outbound_submenu = Submenu::new(label, true);
        let (indices, omitted) =
            bounded_indices(&group.nodes, MAX_TRAY_OUTBOUND_NODES, |n| n.active);
        for (slot, idx) in indices.into_iter().enumerate() {
            let node = &group.nodes[idx];
            let item_id = format!("verve.tray.g{generation}.outbound.{slot}");
            next_dynamic_map.insert(
                item_id.clone(),
                TrayRichAction::SelectOutboundNode {
                    group: group.name.clone(),
                    node: node.name.clone(),
                },
            );
            let raw_text = match node.delay_ms {
                Some(ms) => format!(
                    "{} ({ms} ms)",
                    truncate_label_chars(&node.name, MAX_TRAY_LABEL_CHARS)
                ),
                None => truncate_label_chars(&node.name, MAX_TRAY_LABEL_CHARS),
            };
            let text = format_menu_label(&raw_text, false);
            let item = CheckMenuItem::with_id(item_id, text, true, node.active, None);
            outbound_submenu
                .append(&item)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        if omitted > 0 {
            let more_note = MenuItem::new(format!("… (+{omitted} more)"), false, None);
            outbound_submenu
                .append(&more_note)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&outbound_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if dynamic.show_restart_kernel {
        let restart_item = MenuItem::with_id(
            ID_RESTART_KERNEL,
            format_menu_label(&dynamic.restart_kernel_label, false),
            true,
            None,
        );
        menu.append(&restart_item)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if !dynamic.more.is_empty() {
        let more_submenu = Submenu::new(format_menu_label(&dynamic.more_label, false), true);
        for (idx, item) in dynamic.more.iter().enumerate() {
            let item_id = format!("verve.tray.g{generation}.more.{idx}");
            next_dynamic_map.insert(item_id.clone(), item.action.clone());
            let entry = MenuItem::with_id(
                item_id,
                format_menu_label(&item.label, true),
                item.enabled,
                None,
            );
            more_submenu
                .append(&entry)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&more_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    menu.append_items(&[&PredefinedMenuItem::separator(), &quit])
        .map_err(|err| SysError::Tray(err.to_string()))?;

    if let Some(map_slot) = DYNAMIC_ID_MAP.get() {
        map_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(generation, next_dynamic_map);
    }

    Ok(menu)
}

impl TrayObjects {
    fn set_icon_state(&mut self, next_icon_state: TrayIconState) -> Result<(), SysError> {
        let size = tray_icon_size();
        let (icon, is_template) = build_icon_for_state(next_icon_state, size)?;
        #[cfg(target_os = "macos")]
        let res = if is_template {
            self.tray_icon.set_icon_templated(Some(icon))
        } else {
            self.tray_icon.set_icon(Some(icon))
        };
        #[cfg(not(target_os = "macos"))]
        let res = {
            let _ = is_template;
            self.tray_icon.set_icon(Some(icon))
        };
        res.map_err(|err| SysError::Tray(err.to_string()))?;
        self.last_icon_state = next_icon_state;
        Ok(())
    }

    pub(crate) fn apply_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        if self.last_state.as_ref() == Some(state)
            && self.last_icon_state == self.desired_icon_state
        {
            return Ok(());
        }

        let menu = build_menu(state, &self.last_dynamic)?;
        self.tray_icon.set_menu(Some(Box::new(menu)));

        let next_icon_state = state.icon_state();
        self.desired_icon_state = next_icon_state;
        self.last_state = Some(state.clone());

        let icon_result = if next_icon_state != self.last_icon_state {
            self.set_icon_state(next_icon_state)
        } else {
            Ok(())
        };

        self.refresh_tooltip();
        icon_result
    }

    /// Re-applies the latest desired icon, tooltip, and menu after Windows Explorer restarts
    /// (`TaskbarCreated`) so any state transitions that occurred while Explorer was down are
    /// immediately reflected on the recreated taskbar icon.
    #[cfg(windows)]
    pub(crate) fn reapply_after_taskbar_created(&mut self) {
        if let Err(err) = self.set_icon_state(self.desired_icon_state) {
            tracing::warn!(
                error = %err,
                "failed to re-apply tray icon after TaskbarCreated"
            );
        }
        if let Some(state) = self.last_state.clone()
            && let Ok(menu) = build_menu(&state, &self.last_dynamic)
        {
            self.tray_icon.set_menu(Some(Box::new(menu)));
        }
        self.last_tooltip.clear();
        self.refresh_tooltip();
    }

    pub(crate) fn apply_tooltip_detail(&mut self, detail: &str) {
        if self.tooltip_detail != detail {
            detail.clone_into(&mut self.tooltip_detail);
            self.refresh_tooltip();
        }
    }

    fn refresh_tooltip(&mut self) {
        let Some(state) = self.last_state.as_ref() else {
            return;
        };
        let mut tooltip = format!(
            "Verve ({}{}{})",
            state.active_mode_label(),
            if state.system_proxy_enabled {
                format!(", {}", state.labels.system_proxy)
            } else {
                String::new()
            },
            if state.tun_enabled {
                format!(", {}", state.labels.tun_mode)
            } else {
                String::new()
            }
        );
        if !self.tooltip_detail.is_empty() {
            tooltip.push('\n');
            tooltip.push_str(&self.tooltip_detail);
        }
        let tooltip = truncate_tooltip_utf16(&tooltip, TOOLTIP_MAX_UTF16_UNITS);
        if tooltip != self.last_tooltip {
            let _ = self.tray_icon.set_tooltip(Some(&tooltip));
            self.last_tooltip = tooltip;
        }
    }

    pub(crate) fn apply_dynamic_menu(&mut self, dynamic: &TrayDynamicMenu) -> Result<(), SysError> {
        if &self.last_dynamic == dynamic {
            return Ok(());
        }
        self.last_dynamic = dynamic.clone();
        let state = self.last_state.clone().unwrap_or_else(|| TrayMenuState {
            proxy_mode: "rule".into(),
            ..Default::default()
        });
        let menu = build_menu(&state, &self.last_dynamic)?;
        self.tray_icon.set_menu(Some(Box::new(menu)));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_truncation_respects_utf16_code_unit_limit_for_emoji() {
        // Each '🚀' takes 2 UTF-16 code units. 70 rockets = 140 UTF-16 units (> 127).
        let rockets = "🚀".repeat(70);
        let truncated = truncate_tooltip_utf16(&rockets, TOOLTIP_MAX_UTF16_UNITS);
        assert!(
            truncated.encode_utf16().count() <= TOOLTIP_MAX_UTF16_UNITS,
            "got {} UTF-16 units",
            truncated.encode_utf16().count()
        );
        assert_eq!(truncated.chars().count(), 63); // 63 * 2 = 126 <= 127
    }

    #[test]
    fn menu_label_truncation_and_windows_ampersand_escaping() {
        let long = "a".repeat(80);
        let truncated = truncate_label_chars(&long, MAX_TRAY_LABEL_CHARS);
        assert_eq!(truncated.chars().count(), MAX_TRAY_LABEL_CHARS);
        assert!(truncated.ends_with('…'));

        let formatted = format_menu_label("AT&T & Friends", true);
        #[cfg(windows)]
        assert_eq!(formatted, "AT&&T && Friends");
        #[cfg(not(windows))]
        assert_eq!(formatted, "AT&T & Friends");
    }

    #[test]
    fn bounded_indices_preserves_active_item_past_cap() {
        let items: Vec<usize> = (0..100).collect();
        let (indices, omitted) = bounded_indices(&items, 50, |&v| v == 87);
        assert_eq!(indices.len(), 50);
        assert_eq!(omitted, 50);
        assert!(indices.contains(&87));
    }

    #[test]
    fn generational_dynamic_map_retains_recent_generations_and_evicts_old() {
        let mut map = GenerationalDynamicMap::default();
        for g in 1..=6u64 {
            let mut m = HashMap::new();
            m.insert(
                format!("verve.tray.g{g}.profile.0"),
                TrayRichAction::SelectProfile(format!("p{g}")),
            );
            map.push(g, m);
        }
        // Generations 3..=6 retained, 1..=2 evicted.
        assert_eq!(map.get("verve.tray.g1.profile.0"), None);
        assert_eq!(map.get("verve.tray.g2.profile.0"), None);
        assert_eq!(
            map.get("verve.tray.g3.profile.0"),
            Some(TrayRichAction::SelectProfile("p3".into()))
        );
        assert_eq!(
            map.get("verve.tray.g6.profile.0"),
            Some(TrayRichAction::SelectProfile("p6".into()))
        );
    }
}
