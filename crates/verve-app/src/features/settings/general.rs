//! General & Appearance settings category: scoped form state, theme mode, Material 3
//! dynamic accent seed presets & custom HEX input, UI language, compact grouped startup
//! toggles, and progressive-disclosure global hotkeys (collapsed when disabled).

mod appearance;
mod hotkeys;
mod shortcut;
mod startup;

pub use shortcut::format_recorded_hotkey;

use super::SettingsView;
use gpui::{
    AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Styled, Subscription, Window, div, px,
};
use gpui_material::theme::Argb;
use gpui_material::{ColorPickerEvent, ColorPickerState};
use std::collections::BTreeMap;
use verve_core::config::HotkeysConfig;
use verve_core::sys::{HotkeyAction, HotkeySyncReport};
use verve_core::{Revision, SettingsSlice};
use verve_ui_kit::DEFAULT_SEED_ARGB;

/// Ordered list of the 5 configurable global hotkey actions.
const ALL_HOTKEY_ACTIONS: [HotkeyAction; 5] = [
    HotkeyAction::ToggleWindow,
    HotkeyAction::ToggleSystemProxy,
    HotkeyAction::ToggleTun,
    HotkeyAction::CycleProxyMode,
    HotkeyAction::RestartKernel,
];

fn hotkey_value_in_config(hotkeys: &HotkeysConfig, action: HotkeyAction) -> &str {
    match action {
        HotkeyAction::ToggleWindow => hotkeys.toggle_window.as_deref().unwrap_or(""),
        HotkeyAction::ToggleSystemProxy => hotkeys.toggle_system_proxy.as_deref().unwrap_or(""),
        HotkeyAction::ToggleTun => hotkeys.toggle_tun.as_deref().unwrap_or(""),
        HotkeyAction::CycleProxyMode => hotkeys.cycle_proxy_mode.as_deref().unwrap_or(""),
        HotkeyAction::RestartKernel => hotkeys.restart_kernel.as_deref().unwrap_or(""),
    }
}

#[derive(Debug, Default)]
struct GeneralDirty {
    hotkey_toggle_window: bool,
    hotkey_toggle_system_proxy: bool,
    hotkey_toggle_tun: bool,
    hotkey_cycle_proxy_mode: bool,
    hotkey_restart_kernel: bool,
}

impl GeneralDirty {
    const fn any_hotkeys(&self) -> bool {
        self.hotkey_toggle_window
            || self.hotkey_toggle_system_proxy
            || self.hotkey_toggle_tun
            || self.hotkey_cycle_proxy_mode
            || self.hotkey_restart_kernel
    }

    const fn any(&self) -> bool {
        self.any_hotkeys()
    }

    fn is_hotkey_dirty(&self, action: HotkeyAction) -> bool {
        match action {
            HotkeyAction::ToggleWindow => self.hotkey_toggle_window,
            HotkeyAction::ToggleSystemProxy => self.hotkey_toggle_system_proxy,
            HotkeyAction::ToggleTun => self.hotkey_toggle_tun,
            HotkeyAction::CycleProxyMode => self.hotkey_cycle_proxy_mode,
            HotkeyAction::RestartKernel => self.hotkey_restart_kernel,
        }
    }

    fn set_hotkey_dirty(&mut self, action: HotkeyAction, dirty: bool) {
        match action {
            HotkeyAction::ToggleWindow => self.hotkey_toggle_window = dirty,
            HotkeyAction::ToggleSystemProxy => self.hotkey_toggle_system_proxy = dirty,
            HotkeyAction::ToggleTun => self.hotkey_toggle_tun = dirty,
            HotkeyAction::CycleProxyMode => self.hotkey_cycle_proxy_mode = dirty,
            HotkeyAction::RestartKernel => self.hotkey_restart_kernel = dirty,
        }
    }

    fn clear_hotkeys(&mut self) {
        self.hotkey_toggle_window = false;
        self.hotkey_toggle_system_proxy = false;
        self.hotkey_toggle_tun = false;
        self.hotkey_cycle_proxy_mode = false;
        self.hotkey_restart_kernel = false;
    }
}

struct GeneralInputs {
    seed_color_picker: Entity<ColorPickerState>,
    recorder_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the General & Appearance settings category.
#[derive(Default)]
pub(super) struct GeneralSectionState {
    inputs: Option<GeneralInputs>,
    dirty: GeneralDirty,
    hotkey_drafts: BTreeMap<HotkeyAction, String>,
    recording_action: Option<HotkeyAction>,
    hotkeys_saving: bool,
    hotkeys_form_error: Option<String>,
    hotkey_sync_report: Option<HotkeySyncReport>,
    hotkey_action_errors: BTreeMap<HotkeyAction, String>,
    synced_revision: Revision,
}

impl GeneralSectionState {
    pub(super) const fn draft_status(&self) -> super::edits::DraftStatus {
        super::edits::DraftStatus {
            dirty: self.dirty.any(),
            saving: self.hotkeys_saving,
        }
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = GeneralDirty::default();
    }

    fn ensure_inputs(
        &mut self,
        settings: &SettingsSlice,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> &GeneralInputs {
        let syncable = &settings.syncable;
        let active_seed = syncable.theme_seed_color.unwrap_or(DEFAULT_SEED_ARGB);

        if self.inputs.is_none() {
            let seed_color_picker = cx.new(|cx| {
                ColorPickerState::new(window, cx).default_argb(
                    Argb::from_u32(active_seed),
                    window,
                    cx,
                )
            });
            let recorder_focus = cx.focus_handle();

            for action in ALL_HOTKEY_ACTIONS {
                self.hotkey_drafts.insert(
                    action,
                    hotkey_value_in_config(&syncable.hotkeys, action).to_owned(),
                );
            }
            self.hotkey_action_errors.clear();
            for err in &settings.hotkey_registration_errors {
                self.hotkey_action_errors
                    .insert(err.action, err.message.clone());
            }

            let subs = vec![cx.subscribe_in(
                &seed_color_picker,
                window,
                |this, _, ev: &ColorPickerEvent, window, cx| {
                    if let Some(argb) = ev.argb() {
                        let raw = argb.to_u32();
                        let current = this
                            .store
                            .read(cx)
                            .settings()
                            .syncable
                            .theme_seed_color
                            .unwrap_or(DEFAULT_SEED_ARGB);
                        if raw != current {
                            this.apply_seed_color(Some(raw), window, cx);
                        }
                    }
                },
            )];

            self.synced_revision = settings.revision;
            return self.inputs.insert(GeneralInputs {
                seed_color_picker,
                recorder_focus,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            let target_argb = Argb::from_u32(active_seed);
            if inputs.seed_color_picker.read(cx).argb(cx) != Some(target_argb) {
                inputs
                    .seed_color_picker
                    .update(cx, |state, cx| state.set_argb(target_argb, window, cx));
            }
            for action in ALL_HOTKEY_ACTIONS {
                if !self.dirty.is_hotkey_dirty(action) {
                    self.hotkey_drafts.insert(
                        action,
                        hotkey_value_in_config(&syncable.hotkeys, action).to_owned(),
                    );
                    if let Some(err) = settings
                        .hotkey_registration_errors
                        .iter()
                        .find(|err| err.action == action)
                    {
                        self.hotkey_action_errors
                            .insert(action, err.message.clone());
                    } else {
                        self.hotkey_action_errors.remove(&action);
                    }
                }
            }
            self.synced_revision = settings.revision;
        }
        inputs
    }
}

impl SettingsView {
    /// Reverts unsaved General / Hotkeys drafts back to persisted settings and clears dirty flags.
    pub fn discard_general_drafts(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.general.clear_dirty();
        self.general.recording_action = None;
        self.general.hotkeys_form_error = None;
        let settings = self.store.read(cx).settings().clone();
        self.general.hotkey_action_errors.clear();
        for err in &settings.hotkey_registration_errors {
            self.general
                .hotkey_action_errors
                .insert(err.action, err.message.clone());
        }
        let hotkeys = &settings.syncable.hotkeys;
        for action in ALL_HOTKEY_ACTIONS {
            self.general
                .hotkey_drafts
                .insert(action, hotkey_value_in_config(hotkeys, action).to_owned());
        }
        cx.notify();
    }

    pub(super) fn save_dirty_general_forms(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.general.dirty.any_hotkeys() {
            self.apply_hotkeys_form(window, cx)
        } else {
            true
        }
    }

    pub(super) fn render_general_category(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.general.ensure_inputs(&settings, window, cx);

        div()
            .id("settings-category-general")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(self.render_appearance_card(&settings, cx))
            .child(self.render_language_startup_card(&settings, cx))
            .child(self.render_hotkeys_card(&settings, cx))
    }
}
