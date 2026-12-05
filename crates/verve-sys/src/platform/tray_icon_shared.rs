//! Shared `tray-icon` menu builder and event dispatcher for Windows and macOS native trays.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use tokio::sync::mpsc;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::SysError;
use crate::tray::{
    TrayAction, TrayDynamicMenu, TrayIconState, TrayMenuLabels, TrayMenuState, TrayRichAction,
    render_tray_icon_rgba,
};

const ICON_SIZE: u32 = 32;
const ID_TOGGLE_WINDOW: &str = "verve.tray.toggle_window";
const ID_MODE_RULE: &str = "verve.tray.mode.rule";
const ID_MODE_GLOBAL: &str = "verve.tray.mode.global";
const ID_MODE_DIRECT: &str = "verve.tray.mode.direct";
const ID_SYSTEM_PROXY: &str = "verve.tray.system_proxy";
const ID_TUN: &str = "verve.tray.tun";
const ID_RESTART_KERNEL: &str = "verve.tray.restart_kernel";
/// Tooltip text is truncated to this many characters (Windows `szTip` holds 128 UTF-16 units).
const TOOLTIP_MAX_CHARS: usize = 120;
const ID_QUIT: &str = "verve.tray.quit";

struct ActionSink {
    basic_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
}

static ACTIVE_SINKS: OnceLock<Mutex<Option<ActionSink>>> = OnceLock::new();
static DYNAMIC_ID_MAP: OnceLock<Mutex<HashMap<String, TrayRichAction>>> = OnceLock::new();
static HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();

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

    let _ = DYNAMIC_ID_MAP.get_or_init(|| Mutex::new(HashMap::new()));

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
                let action = map_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(id)
                    .cloned();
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

pub(crate) struct TrayObjects {
    tray_icon: TrayIcon,
    last_state: Option<TrayMenuState>,
    last_dynamic: TrayDynamicMenu,
    last_icon_state: TrayIconState,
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

    let icon = Icon::from_rgba(
        render_tray_icon_rgba(TrayIconState::Idle, ICON_SIZE),
        ICON_SIZE,
        ICON_SIZE,
    )
    .map_err(|err| SysError::Tray(err.to_string()))?;

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .with_tooltip("Verve")
        .with_menu_on_left_click(false)
        .build()
        .map_err(|err| SysError::Tray(err.to_string()))?;

    Ok(TrayObjects {
        tray_icon,
        last_state: None,
        last_dynamic: dynamic,
        last_icon_state: TrayIconState::Idle,
        last_tooltip: "Verve".to_owned(),
        tooltip_detail: String::new(),
    })
}

fn build_menu(state: &TrayMenuState, dynamic: &TrayDynamicMenu) -> Result<Menu, SysError> {
    let toggle_label = if state.window_visible {
        &state.labels.hide_window
    } else {
        &state.labels.show_window
    };
    let toggle_window = MenuItem::with_id(ID_TOGGLE_WINDOW, toggle_label, true, None);
    let mode_rule = CheckMenuItem::with_id(
        ID_MODE_RULE,
        &state.labels.mode_rule,
        true,
        state.proxy_mode.eq_ignore_ascii_case("rule"),
        None,
    );
    let mode_global = CheckMenuItem::with_id(
        ID_MODE_GLOBAL,
        &state.labels.mode_global,
        true,
        state.proxy_mode.eq_ignore_ascii_case("global"),
        None,
    );
    let mode_direct = CheckMenuItem::with_id(
        ID_MODE_DIRECT,
        &state.labels.mode_direct,
        true,
        state.proxy_mode.eq_ignore_ascii_case("direct"),
        None,
    );
    let system_proxy = CheckMenuItem::with_id(
        ID_SYSTEM_PROXY,
        &state.labels.system_proxy,
        true,
        state.system_proxy_enabled,
        None,
    );
    let tun = CheckMenuItem::with_id(
        ID_TUN,
        &state.labels.tun_mode,
        true,
        state.tun_enabled,
        None,
    );
    let quit = MenuItem::with_id(ID_QUIT, &state.labels.quit, true, None);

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
        let profiles_submenu = Submenu::new(&dynamic.profiles_label, true);
        for (idx, profile) in dynamic.profiles.iter().enumerate() {
            let item_id = format!("verve.tray.profile.{idx}");
            next_dynamic_map.insert(
                item_id.clone(),
                TrayRichAction::SelectProfile(profile.id.clone()),
            );
            let item = CheckMenuItem::with_id(item_id, &profile.name, true, profile.active, None);
            profiles_submenu
                .append(&item)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&profiles_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if let Some(group) = dynamic.primary_group.as_ref()
        && !group.nodes.is_empty()
    {
        let label = match group.selected.as_deref() {
            Some(sel) if !sel.is_empty() => format!("{}: {sel}", dynamic.outbound_label),
            _ => dynamic.outbound_label.clone(),
        };
        let outbound_submenu = Submenu::new(label, true);
        for (idx, node) in group.nodes.iter().enumerate() {
            let item_id = format!("verve.tray.outbound.{idx}");
            next_dynamic_map.insert(
                item_id.clone(),
                TrayRichAction::SelectOutboundNode {
                    group: group.name.clone(),
                    node: node.name.clone(),
                },
            );
            let text = match node.delay_ms {
                Some(ms) => format!("{} ({ms} ms)", node.name),
                None => node.name.clone(),
            };
            let item = CheckMenuItem::with_id(item_id, text, true, node.active, None);
            outbound_submenu
                .append(&item)
                .map_err(|err| SysError::Tray(err.to_string()))?;
        }
        menu.append(&outbound_submenu)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if dynamic.show_restart_kernel {
        let restart_item =
            MenuItem::with_id(ID_RESTART_KERNEL, &dynamic.restart_kernel_label, true, None);
        menu.append(&restart_item)
            .map_err(|err| SysError::Tray(err.to_string()))?;
    }

    if !dynamic.more.is_empty() {
        let more_submenu = Submenu::new(&dynamic.more_label, true);
        for (idx, item) in dynamic.more.iter().enumerate() {
            let item_id = format!("verve.tray.more.{idx}");
            next_dynamic_map.insert(item_id.clone(), item.action.clone());
            let entry = MenuItem::with_id(item_id, &item.label, item.enabled, None);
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
        *map_slot.lock().unwrap_or_else(|p| p.into_inner()) = next_dynamic_map;
    }

    Ok(menu)
}

impl TrayObjects {
    pub(crate) fn apply_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        if self.last_state.as_ref() == Some(state) {
            return Ok(());
        }

        let menu = build_menu(state, &self.last_dynamic)?;
        self.tray_icon.set_menu(Some(Box::new(menu)));

        let next_icon_state = state.icon_state();
        if next_icon_state != self.last_icon_state {
            let icon = Icon::from_rgba(
                render_tray_icon_rgba(next_icon_state, ICON_SIZE),
                ICON_SIZE,
                ICON_SIZE,
            )
            .map_err(|err| SysError::Tray(err.to_string()))?;
            self.tray_icon
                .set_icon(Some(icon))
                .map_err(|err| SysError::Tray(err.to_string()))?;
            self.last_icon_state = next_icon_state;
        }

        self.last_state = Some(state.clone());
        self.refresh_tooltip();
        Ok(())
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
        let tooltip: String = tooltip.chars().take(TOOLTIP_MAX_CHARS).collect();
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
