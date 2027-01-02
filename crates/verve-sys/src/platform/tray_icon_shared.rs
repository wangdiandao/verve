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
    LeftClickDebouncer, MAX_TRAY_GROUPS, MAX_TRAY_PROFILES, RETAINED_MENU_GENERATIONS, TrayAction,
    TrayDynamicMenu, TrayIconState, TrayMenuLabels, TrayMenuState, TrayOutboundGroup,
    TrayRichAction, adaptive_tray_nodes_per_group, bounded_tray_indices, render_tray_icon_rgba,
    resolve_left_click_debounce,
};

const DEFAULT_ICON_SIZE: u32 = 32;
const ID_TOGGLE_WINDOW: &str = "verve.tray.toggle_window";
const ID_SHOW_WINDOW: &str = "verve.tray.show_window";
const ID_HIDE_WINDOW: &str = "verve.tray.hide_window";
const ID_MODE_RULE: &str = "verve.tray.mode.rule";
const ID_MODE_GLOBAL: &str = "verve.tray.mode.global";
const ID_MODE_DIRECT: &str = "verve.tray.mode.direct";
const ID_SYSTEM_PROXY: &str = "verve.tray.system_proxy";
const ID_TUN: &str = "verve.tray.tun";
const ID_COPY_TERMINAL_PROXY: &str = "verve.tray.copy_terminal_proxy";
const ID_RESTART_KERNEL: &str = "verve.tray.restart_kernel";
const ID_QUIT: &str = "verve.tray.quit";

/// Windows `NOTIFYICONDATAW::szTip` holds 128 UTF-16 code units including the trailing NUL.
const TOOLTIP_MAX_UTF16_UNITS: usize = 127;
/// Maximum character length for a single dynamic submenu label.
const MAX_TRAY_LABEL_CHARS: usize = 64;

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
static LEFT_CLICK_DEBOUNCER: OnceLock<Mutex<LeftClickDebouncer>> = OnceLock::new();
static MENU_GENERATION: AtomicU64 = AtomicU64::new(1);
static HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();

fn effective_left_click_debounce() -> std::time::Duration {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
        // SAFETY: `GetDoubleClickTime` is a pure read-only Win32 query returning milliseconds.
        let ms = unsafe { GetDoubleClickTime() };
        resolve_left_click_debounce(Some(ms))
    }
    #[cfg(not(windows))]
    {
        resolve_left_click_debounce(None)
    }
}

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
    let _ = LEFT_CLICK_DEBOUNCER
        .get_or_init(|| Mutex::new(LeftClickDebouncer::new(effective_left_click_debounce())));

    HANDLERS_INSTALLED.get_or_init(|| {
        MenuEvent::set_event_handler(Some(|event: MenuEvent| {
            let id = event.id().as_ref();
            let basic = match id {
                ID_TOGGLE_WINDOW => Some(TrayAction::ToggleWindow),
                ID_SHOW_WINDOW => Some(TrayAction::ShowWindow),
                ID_HIDE_WINDOW => Some(TrayAction::HideWindow),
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
            if id == ID_COPY_TERMINAL_PROXY {
                dispatch_rich(TrayRichAction::CopyTerminalProxyCommand);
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
                let allowed = LEFT_CLICK_DEBOUNCER
                    .get_or_init(|| {
                        Mutex::new(LeftClickDebouncer::new(effective_left_click_debounce()))
                    })
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .allow_now();
                if allowed {
                    dispatch_basic(TrayAction::ToggleWindow);
                }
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
        active_page: None,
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

fn append_group_nodes_submenu(
    submenu: &Submenu,
    group: &TrayOutboundGroup,
    group_slot: usize,
    per_group_cap: usize,
    generation: u64,
    dynamic: &TrayDynamicMenu,
    next_dynamic_map: &mut HashMap<String, TrayRichAction>,
) -> Result<(), SysError> {
    let (indices, local_omitted) = bounded_tray_indices(&group.nodes, per_group_cap, |n| n.active);
    for (slot, idx) in indices.into_iter().enumerate() {
        let node = &group.nodes[idx];
        let item_id = format!("verve.tray.g{generation}.outbound.{group_slot}.{slot}");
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
        submenu
            .append(&item)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }
    let total_omitted = group.omitted_nodes.saturating_add(local_omitted);
    if total_omitted > 0 {
        let more_note = MenuItem::new(
            format_menu_label(&dynamic.format_omitted_label(total_omitted), false),
            false,
            None,
        );
        submenu
            .append(&more_note)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }
    Ok(())
}

fn build_menu(state: &TrayMenuState, dynamic: &TrayDynamicMenu) -> Result<Menu, SysError> {
    let (toggle_id, toggle_label) = if state.window_visible {
        (
            ID_HIDE_WINDOW,
            format_menu_label(&state.labels.hide_window, false),
        )
    } else {
        (
            ID_SHOW_WINDOW,
            format_menu_label(&state.labels.show_window, false),
        )
    };
    let toggle_window = MenuItem::with_id(toggle_id, toggle_label, true, None);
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
    menu.append(&toggle_window)
        .map_err(|err| SysError::Tray(err.to_string()))?;
    let generation = MENU_GENERATION.fetch_add(1, Ordering::Relaxed);
    let mut next_dynamic_map: HashMap<String, TrayRichAction> = HashMap::new();
    if !dynamic.pages.is_empty() {
        let pages = Submenu::new(format_menu_label(&dynamic.pages_label, false), true);
        for (idx, (page, label)) in dynamic.pages.iter().enumerate() {
            let id = format!("verve.tray.g{generation}.page.{idx}");
            next_dynamic_map.insert(id.clone(), TrayRichAction::OpenPage(page.clone()));
            // A native checkbox would toggle before the shell can approve navigation.
            let label = format_menu_label(label, false);
            let label = if state.active_page.as_ref() == Some(page) {
                format!("✓ {label}")
            } else {
                label
            };
            pages
                .append(&MenuItem::with_id(id, label, true, None))
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&pages)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }
    menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &mode_rule,
        &mode_global,
        &mode_direct,
        &PredefinedMenuItem::separator(),
        &system_proxy,
        &tun,
    ])
    .map_err(|err| SysError::Tray(err.to_string()))?;

    let non_empty_groups: Vec<&TrayOutboundGroup> = dynamic
        .outbound_groups
        .iter()
        .filter(|g| !g.nodes.is_empty())
        .collect();
    let has_dynamic_sections = !dynamic.profiles.is_empty()
        || !non_empty_groups.is_empty()
        || dynamic.show_copy_terminal_proxy
        || dynamic.show_restart_kernel
        || !dynamic.more.is_empty();

    if has_dynamic_sections {
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    let mut reserved_items = dynamic.pages.len()
        + usize::from(!dynamic.pages.is_empty())
        + usize::from(dynamic.show_copy_terminal_proxy)
        + usize::from(dynamic.show_restart_kernel)
        + if dynamic.more.is_empty() {
            0
        } else {
            1 + dynamic.more.len()
        };

    if !dynamic.profiles.is_empty() {
        let profiles_submenu =
            Submenu::new(format_menu_label(&dynamic.profiles_label, false), true);
        let (indices, local_omitted) =
            bounded_tray_indices(&dynamic.profiles, MAX_TRAY_PROFILES, |p| p.active);
        let total_omitted = dynamic.omitted_profiles.saturating_add(local_omitted);
        reserved_items += 1 + indices.len() + usize::from(total_omitted > 0);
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
        if total_omitted > 0 {
            let more_note = MenuItem::new(
                format_menu_label(&dynamic.format_omitted_label(total_omitted), false),
                false,
                None,
            );
            profiles_submenu
                .append(&more_note)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&profiles_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if !non_empty_groups.is_empty() {
        let visible_groups = &non_empty_groups[..non_empty_groups.len().min(MAX_TRAY_GROUPS)];
        let local_omitted_groups = non_empty_groups.len().saturating_sub(visible_groups.len());
        let total_omitted_groups = dynamic.omitted_groups.saturating_add(local_omitted_groups);
        let group_overhead = if visible_groups.len() == 1 {
            1 + usize::from(
                visible_groups[0].omitted_nodes > 0
                    || visible_groups[0].nodes.len() > crate::tray::MAX_TRAY_NODES_SINGLE_GROUP,
            )
        } else {
            1 + visible_groups.len() * 2 + usize::from(total_omitted_groups > 0)
        };
        let per_group_cap =
            adaptive_tray_nodes_per_group(visible_groups.len(), reserved_items + group_overhead);

        if visible_groups.len() == 1 {
            let group = visible_groups[0];
            let title_prefix = if group.name.eq_ignore_ascii_case("GLOBAL") {
                format_menu_label(&dynamic.outbound_label, false)
            } else {
                format_menu_label(&group.name, true)
            };
            let label = match group.selected.as_deref() {
                Some(sel) if !sel.is_empty() => {
                    format!("{title_prefix}: {}", format_menu_label(sel, true))
                }
                _ => title_prefix,
            };
            let outbound_submenu = Submenu::new(label, true);
            append_group_nodes_submenu(
                &outbound_submenu,
                group,
                0,
                per_group_cap,
                generation,
                dynamic,
                &mut next_dynamic_map,
            )?;
            menu.append(&outbound_submenu)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        } else {
            let parent_prefix = if dynamic.proxies_label.trim().is_empty() {
                format_menu_label(&dynamic.outbound_label, false)
            } else {
                format_menu_label(&dynamic.proxies_label, false)
            };
            let parent_label = match visible_groups[0].selected.as_deref() {
                Some(sel) if !sel.is_empty() => {
                    format!("{parent_prefix}: {}", format_menu_label(sel, true))
                }
                _ => parent_prefix,
            };
            let parent_submenu = Submenu::new(parent_label, true);
            for (group_slot, group) in visible_groups.iter().enumerate() {
                let group_label = match group.selected.as_deref() {
                    Some(sel) if !sel.is_empty() => format!(
                        "{} · {}",
                        format_menu_label(&group.name, true),
                        format_menu_label(sel, true)
                    ),
                    _ => format_menu_label(&group.name, true),
                };
                let group_submenu = Submenu::new(group_label, true);
                append_group_nodes_submenu(
                    &group_submenu,
                    group,
                    group_slot,
                    per_group_cap,
                    generation,
                    dynamic,
                    &mut next_dynamic_map,
                )?;
                parent_submenu
                    .append(&group_submenu)
                    .map_err(|err| SysError::Tray(err.to_string()))?;
            }
            if total_omitted_groups > 0 {
                let more_groups = MenuItem::new(
                    format_menu_label(&dynamic.format_omitted_label(total_omitted_groups), false),
                    false,
                    None,
                );
                parent_submenu
                    .append(&more_groups)
                    .map_err(|err| SysError::Tray(err.to_string()))?;
            }
            menu.append(&parent_submenu)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
    }

    if dynamic.show_copy_terminal_proxy {
        let copy_item = MenuItem::with_id(
            ID_COPY_TERMINAL_PROXY,
            format_menu_label(&dynamic.copy_terminal_proxy_label, false),
            true,
            None,
        );
        menu.append(&copy_item)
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

    /// Coalesces optional state, dynamic menu, and tooltip detail updates into at most one
    /// native menu rebuild and one tooltip refresh.
    pub(crate) fn apply_batch(
        &mut self,
        state: Option<&TrayMenuState>,
        dynamic: Option<&TrayDynamicMenu>,
        detail: Option<&str>,
    ) -> Result<(), SysError> {
        let state_changed = state.is_some_and(|s| self.last_state.as_ref() != Some(s));
        let icon_stale = state.is_some() && self.last_icon_state != self.desired_icon_state;
        let dynamic_changed = dynamic.is_some_and(|d| &self.last_dynamic != d);

        if let Some(d) = dynamic
            && dynamic_changed
        {
            self.last_dynamic = d.clone();
        }

        if state_changed || dynamic_changed || icon_stale {
            let effective_state = state
                .cloned()
                .or_else(|| self.last_state.clone())
                .unwrap_or_else(|| TrayMenuState {
                    proxy_mode: "rule".into(),
                    ..Default::default()
                });
            let menu = build_menu(&effective_state, &self.last_dynamic)?;
            self.tray_icon.set_menu(Some(Box::new(menu)));
        }

        let mut icon_result = Ok(());
        if let Some(s) = state
            && (state_changed || icon_stale)
        {
            let next_icon_state = s.icon_state();
            self.desired_icon_state = next_icon_state;
            self.last_state = Some(s.clone());
            if next_icon_state != self.last_icon_state {
                icon_result = self.set_icon_state(next_icon_state);
            }
        }

        let detail_changed = if let Some(d) = detail
            && self.tooltip_detail != d
        {
            d.clone_into(&mut self.tooltip_detail);
            true
        } else {
            false
        };

        if state_changed || icon_stale || detail_changed {
            self.refresh_tooltip();
        }

        icon_result
    }

    #[allow(dead_code)]
    pub(crate) fn apply_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        self.apply_batch(Some(state), None, None)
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

    #[allow(dead_code)]
    pub(crate) fn apply_tooltip_detail(&mut self, detail: &str) {
        let _ = self.apply_batch(None, None, Some(detail));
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

    #[allow(dead_code)]
    pub(crate) fn apply_dynamic_menu(&mut self, dynamic: &TrayDynamicMenu) -> Result<(), SysError> {
        self.apply_batch(None, Some(dynamic), None)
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
        let (indices, omitted) = bounded_tray_indices(&items, 50, |&v| v == 87);
        assert_eq!(indices.len(), 50);
        assert_eq!(omitted, 50);
        assert!(indices.contains(&87));
    }

    #[test]
    fn generational_dynamic_map_retains_16_generations_and_evicts_older() {
        assert_eq!(RETAINED_MENU_GENERATIONS, 16);
        let mut map = GenerationalDynamicMap::default();
        for g in 1..=18u64 {
            let mut m = HashMap::new();
            m.insert(
                format!("verve.tray.g{g}.profile.0"),
                TrayRichAction::SelectProfile(format!("p{g}")),
            );
            map.push(g, m);
        }
        // Generations 3..=18 retained (16 generations), 1..=2 evicted.
        assert_eq!(map.get("verve.tray.g1.profile.0"), None);
        assert_eq!(map.get("verve.tray.g2.profile.0"), None);
        assert_eq!(
            map.get("verve.tray.g3.profile.0"),
            Some(TrayRichAction::SelectProfile("p3".into()))
        );
        assert_eq!(
            map.get("verve.tray.g18.profile.0"),
            Some(TrayRichAction::SelectProfile("p18".into()))
        );
    }

    #[test]
    fn build_menu_handles_1_5_and_20_groups_within_400_item_budget() {
        use crate::tray::{MAX_TRAY_TOTAL_DYNAMIC_ITEMS, TrayOutboundNodeItem, TrayProfileItem};

        let _ = DYNAMIC_ID_MAP.get_or_init(|| Mutex::new(GenerationalDynamicMap::default()));
        let state = TrayMenuState {
            window_visible: true,
            proxy_mode: "rule".into(),
            ..Default::default()
        };

        for group_count in [1usize, 5, 20] {
            let profiles: Vec<TrayProfileItem> = (0..35)
                .map(|i| TrayProfileItem {
                    id: format!("p-{i}"),
                    name: format!("Profile & {i}"),
                    active: i == 33,
                })
                .collect();
            let groups: Vec<TrayOutboundGroup> = (0..group_count)
                .map(|g| {
                    let nodes: Vec<TrayOutboundNodeItem> = (0..80)
                        .map(|n| TrayOutboundNodeItem {
                            name: format!("g{g}-node-{n}"),
                            delay_ms: Some((n as u32) + 10),
                            active: n == 75,
                        })
                        .collect();
                    TrayOutboundGroup {
                        name: format!("Group {g}"),
                        selected: Some(format!("g{g}-node-75")),
                        nodes,
                        omitted_nodes: 0,
                    }
                })
                .collect();
            let dynamic = TrayDynamicMenu {
                pages: vec![("activity".into(), "Activity".into())],
                profiles,
                outbound_groups: groups,
                show_copy_terminal_proxy: true,
                show_restart_kernel: true,
                ..Default::default()
            };
            let menu = build_menu(&state, &dynamic).expect("native menu build must succeed");
            let gen_id = MENU_GENERATION.load(Ordering::Relaxed) - 1;
            let guard = DYNAMIC_ID_MAP
                .get()
                .unwrap()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (_, registered) = guard
                .generations
                .iter()
                .rev()
                .find(|(g, _)| *g == gen_id)
                .expect("generation recorded in map");
            assert!(
                registered.len() <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS,
                "group_count={group_count} registered {} dynamic items (> 400)",
                registered.len()
            );
            assert!(
                registered
                    .values()
                    .any(|action| action == &TrayRichAction::OpenPage("activity".into()))
            );
            let shown_groups = group_count.min(MAX_TRAY_GROUPS);
            for g in 0..shown_groups {
                let expected = TrayRichAction::SelectOutboundNode {
                    group: format!("Group {g}"),
                    node: format!("g{g}-node-75"),
                };
                assert!(
                    registered.values().any(|action| action == &expected),
                    "active node for Group {g} must be registered in menu action map"
                );
            }
            drop(menu);
        }
    }
}
