//! General & Appearance settings category: scoped form state, theme mode, Material 3
//! dynamic accent seed presets & custom HEX input, UI language, compact grouped startup
//! toggles, and progressive-disclosure global hotkeys (collapsed when disabled).

use std::collections::BTreeMap;

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    Keystroke, ParentElement, SharedString, Styled, Subscription, Window, div, px,
};
use gpui_material::theme::{Argb, ColorRole, LogicalEdges};
use gpui_material::{
    Button, ColorPicker, ColorPickerColors, ColorPickerEvent, ColorPickerPreset, ColorPickerState,
    ControlSize, ListSection, SemanticTone, Switch, Text,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{HotkeysConfig, normalize_hotkey_shortcut};
use verve_core::sys::{HotkeyAction, HotkeyConflictWarning, HotkeySpec, HotkeySyncReport};
use verve_core::{Revision, SettingsSlice};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, EditorialHeader, ModeButtonGroup, ModeOption,
    SEED_COLOR_PRESETS, ThemeSeedPreset, TonalPill, TonalPillTone, UiDensity, apply_theme,
    build_material_theme_with_options, editorial_collapsible, mono_font_family, theme_tokens,
};

use super::validators::normalize_optional_text;
use super::{
    SettingsView, editorial_collapsible_colors, editorial_list_section, setting_content_item,
    setting_control_item, setting_switch_tile, tonal_banner, validation_error_pill,
};
use crate::shell::is_dark_window_appearance;
use crate::shell::nav::{symbol_icon, symbol_icon_state};
use crate::shell::shortcuts::HOTKEY_RECORDER_KEY_CONTEXT;

/// Ordered list of the 5 configurable global hotkey actions.
const ALL_HOTKEY_ACTIONS: [HotkeyAction; 5] = [
    HotkeyAction::ToggleWindow,
    HotkeyAction::ToggleSystemProxy,
    HotkeyAction::ToggleTun,
    HotkeyAction::CycleProxyMode,
    HotkeyAction::RestartKernel,
];

/// Formats a captured GPUI [`Keystroke`] into Verve's canonical global hotkey syntax
/// (`Win+Ctrl+Alt+Shift+<Key>`), matching [`verve_core::sys::HotkeySpec`].
///
/// Returns `None` for standalone modifier presses, bare keys without any modifier, `Escape`,
/// or keys not supported by [`verve_core::sys::HotkeySpec`].
#[must_use]
pub fn format_recorded_hotkey(keystroke: &Keystroke) -> Option<String> {
    let raw_key = if keystroke.key == " " {
        " "
    } else {
        keystroke.key.trim()
    };
    if raw_key.is_empty() {
        return None;
    }

    let lower = raw_key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "escape"
            | "esc"
            | "control"
            | "ctrl"
            | "shift"
            | "alt"
            | "option"
            | "opt"
            | "platform"
            | "meta"
            | "super"
            | "win"
            | "cmd"
            | "command"
            | "capslock"
            | "fn"
    ) {
        return None;
    }

    let mods = &keystroke.modifiers;
    if !(mods.platform || mods.control || mods.alt || mods.shift) {
        return None;
    }

    let primary_key = format_primary_hotkey_token(raw_key, &lower)?;

    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if mods.platform {
        parts.push("Win");
    }
    if mods.control {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }

    let mut formatted = parts.join("+");
    formatted.push('+');
    formatted.push_str(&primary_key);
    Some(formatted)
}

fn format_primary_hotkey_token(raw_key: &str, lower: &str) -> Option<String> {
    if raw_key.len() == 1 {
        let byte = raw_key.as_bytes()[0];
        if byte.is_ascii_alphabetic() {
            return Some(((byte as char).to_ascii_uppercase()).to_string());
        }
        if byte.is_ascii_digit() {
            return Some((byte as char).to_string());
        }
        return match byte {
            b' ' => Some("Space".to_owned()),
            b'-' => Some("Minus".to_owned()),
            b'=' => Some("Equal".to_owned()),
            b'+' => Some("Plus".to_owned()),
            b'[' => Some("BracketLeft".to_owned()),
            b']' => Some("BracketRight".to_owned()),
            b'\\' => Some("Backslash".to_owned()),
            b';' => Some("Semicolon".to_owned()),
            b'\'' => Some("Quote".to_owned()),
            b',' => Some("Comma".to_owned()),
            b'.' => Some("Period".to_owned()),
            b'/' => Some("Slash".to_owned()),
            b'`' => Some("Backquote".to_owned()),
            _ => None,
        };
    }

    if let Some(rest) = lower.strip_prefix('f')
        && !rest.is_empty()
        && !rest.starts_with('0')
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=24).contains(n))
            .map(|n| format!("F{n}"));
    }

    match lower {
        "space" | "spacebar" => Some("Space".to_owned()),
        "tab" => Some("Tab".to_owned()),
        "enter" | "return" => Some("Enter".to_owned()),
        "backspace" | "bs" => Some("Backspace".to_owned()),
        "delete" | "del" => Some("Delete".to_owned()),
        "insert" | "ins" => Some("Insert".to_owned()),
        "home" => Some("Home".to_owned()),
        "end" => Some("End".to_owned()),
        "pageup" | "pgup" => Some("PageUp".to_owned()),
        "pagedown" | "pgdn" | "pgdown" => Some("PageDown".to_owned()),
        "up" | "arrowup" => Some("Up".to_owned()),
        "down" | "arrowdown" => Some("Down".to_owned()),
        "left" | "arrowleft" => Some("Left".to_owned()),
        "right" | "arrowright" => Some("Right".to_owned()),
        "minus" | "hyphen" => Some("Minus".to_owned()),
        "equal" | "equals" => Some("Equal".to_owned()),
        "plus" => Some("Plus".to_owned()),
        "bracketleft" | "lbracket" => Some("BracketLeft".to_owned()),
        "bracketright" | "rbracket" => Some("BracketRight".to_owned()),
        "backslash" => Some("Backslash".to_owned()),
        "semicolon" => Some("Semicolon".to_owned()),
        "quote" | "apostrophe" => Some("Quote".to_owned()),
        "comma" => Some("Comma".to_owned()),
        "period" | "dot" => Some("Period".to_owned()),
        "slash" => Some("Slash".to_owned()),
        "backquote" | "grave" | "tilde" => Some("Backquote".to_owned()),
        _ => None,
    }
}

fn hotkey_value_in_config(hotkeys: &HotkeysConfig, action: HotkeyAction) -> &str {
    match action {
        HotkeyAction::ToggleWindow => hotkeys.toggle_window.as_deref().unwrap_or(""),
        HotkeyAction::ToggleSystemProxy => hotkeys.toggle_system_proxy.as_deref().unwrap_or(""),
        HotkeyAction::ToggleTun => hotkeys.toggle_tun.as_deref().unwrap_or(""),
        HotkeyAction::CycleProxyMode => hotkeys.cycle_proxy_mode.as_deref().unwrap_or(""),
        HotkeyAction::RestartKernel => hotkeys.restart_kernel.as_deref().unwrap_or(""),
    }
}

fn hotkey_action_label_key(action: HotkeyAction) -> &'static str {
    match action {
        HotkeyAction::ToggleWindow => "settings.hotkeys.toggle_window",
        HotkeyAction::ToggleSystemProxy => "settings.hotkeys.toggle_system_proxy",
        HotkeyAction::ToggleTun => "settings.hotkeys.toggle_tun",
        HotkeyAction::CycleProxyMode => "settings.hotkeys.cycle_proxy_mode",
        HotkeyAction::RestartKernel => "settings.hotkeys.restart_kernel",
    }
}

fn hotkey_action_id_slug(action: HotkeyAction) -> &'static str {
    match action {
        HotkeyAction::ToggleWindow => "toggle-window",
        HotkeyAction::ToggleSystemProxy => "toggle-system-proxy",
        HotkeyAction::ToggleTun => "toggle-tun",
        HotkeyAction::CycleProxyMode => "cycle-proxy-mode",
        HotkeyAction::RestartKernel => "restart-kernel",
    }
}

#[derive(Debug, Default)]
pub(super) struct GeneralDirty {
    pub(super) hotkey_toggle_window: bool,
    pub(super) hotkey_toggle_system_proxy: bool,
    pub(super) hotkey_toggle_tun: bool,
    pub(super) hotkey_cycle_proxy_mode: bool,
    pub(super) hotkey_restart_kernel: bool,
}

impl GeneralDirty {
    pub(super) const fn any_hotkeys(&self) -> bool {
        self.hotkey_toggle_window
            || self.hotkey_toggle_system_proxy
            || self.hotkey_toggle_tun
            || self.hotkey_cycle_proxy_mode
            || self.hotkey_restart_kernel
    }

    pub(super) const fn any(&self) -> bool {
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

pub(super) struct GeneralInputs {
    pub(super) seed_color_picker: Entity<ColorPickerState>,
    pub(super) recorder_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the General & Appearance settings category.
#[derive(Default)]
pub(super) struct GeneralSectionState {
    inputs: Option<GeneralInputs>,
    pub(super) dirty: GeneralDirty,
    pub(super) hotkey_drafts: BTreeMap<HotkeyAction, String>,
    pub(super) recording_action: Option<HotkeyAction>,
    pub(super) hotkeys_saving: bool,
    pub(super) hotkeys_form_error: Option<String>,
    pub(super) hotkey_sync_report: Option<HotkeySyncReport>,
    pub(super) hotkey_action_errors: BTreeMap<HotkeyAction, String>,
    synced_revision: Revision,
}

impl GeneralSectionState {
    pub(super) fn clear_dirty(&mut self) {
        self.dirty = GeneralDirty::default();
    }

    pub(super) fn ensure_inputs(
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

/// Returns the localized display label for a curated [`ThemeSeedPreset`].
pub(super) fn preset_localized_label(preset: &ThemeSeedPreset) -> String {
    match preset.id {
        "sage" => rust_i18n::t!("settings.accent.presets.sage").into_owned(),
        "terracotta" => rust_i18n::t!("settings.accent.presets.terracotta").into_owned(),
        "violet" => rust_i18n::t!("settings.accent.presets.violet").into_owned(),
        "ocean" => rust_i18n::t!("settings.accent.presets.ocean").into_owned(),
        "rose" => rust_i18n::t!("settings.accent.presets.rose").into_owned(),
        "deep_teal" => rust_i18n::t!("settings.accent.presets.deep_teal").into_owned(),
        "indigo" => rust_i18n::t!("settings.accent.presets.indigo").into_owned(),
        "ocean_blue" => rust_i18n::t!("settings.accent.presets.ocean_blue").into_owned(),
        "forest_green" => rust_i18n::t!("settings.accent.presets.forest_green").into_owned(),
        "plum" => rust_i18n::t!("settings.accent.presets.plum").into_owned(),
        "amber" => rust_i18n::t!("settings.accent.presets.amber").into_owned(),
        other => other.to_owned(),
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

    /// Commits a dynamic seed color directly through the retained [`ColorPickerState`]
    /// (emitting [`ColorPickerEvent::Change`] and updating the theme live).
    pub fn select_seed_color_in_picker(
        &mut self,
        seed_argb: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let picker = self
            .general
            .ensure_inputs(&settings, window, cx)
            .seed_color_picker
            .clone();
        picker.update(cx, |state, cx| {
            state.select_argb(Argb::from_u32(seed_argb), window, cx);
        });
    }

    /// Applies an [`AppearanceMode`] live and persists it through [`crate::bridge::CommandDispatcher`].
    pub fn apply_theme_mode(&self, mode: AppearanceMode, window: &Window, cx: &mut App) {
        let settings = self.store.read(cx).settings().clone();
        let active_seed = settings
            .syncable
            .theme_seed_color
            .or(Some(DEFAULT_SEED_ARGB));
        let density = UiDensity::from_config_str(&settings.local.ui_density).unwrap_or_default();
        let system_dark = is_dark_window_appearance(window.appearance());
        let contrast =
            crate::shell::effective_contrast(&settings, gpui_material::current_contrast(cx));
        apply_theme(
            build_material_theme_with_options(mode, active_seed, system_dark, density, contrast),
            cx,
        );
        self.commands.set_theme_mode(mode.as_config_str());
    }

    /// Applies a machine-local [`UiDensity`] live and persists it to `local.toml`.
    pub fn apply_ui_density(&self, density: UiDensity, window: &Window, cx: &mut App) {
        let settings = self.store.read(cx).settings().clone();
        let mode = AppearanceMode::from_config_str(&settings.syncable.theme_mode)
            .unwrap_or(AppearanceMode::System);
        let active_seed = settings
            .syncable
            .theme_seed_color
            .or(Some(DEFAULT_SEED_ARGB));
        let system_dark = is_dark_window_appearance(window.appearance());
        let contrast =
            crate::shell::effective_contrast(&settings, gpui_material::current_contrast(cx));
        apply_theme(
            build_material_theme_with_options(mode, active_seed, system_dark, density, contrast),
            cx,
        );
        cx.refresh_windows();
        self.commands.set_ui_density(density.as_config_str());
    }

    /// Applies an optional ARGB dynamic seed color live, syncs the [`ColorPickerState`], and persists it.
    pub fn apply_seed_color(
        &mut self,
        seed_argb: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let picker_ent = self
            .general
            .ensure_inputs(&settings, window, cx)
            .seed_color_picker
            .clone();
        let syncable = &settings.syncable;
        let mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let density = UiDensity::from_config_str(&settings.local.ui_density).unwrap_or_default();
        let system_dark = is_dark_window_appearance(window.appearance());
        let contrast =
            crate::shell::effective_contrast(&settings, gpui_material::current_contrast(cx));
        let effective_seed = seed_argb.unwrap_or(DEFAULT_SEED_ARGB);

        apply_theme(
            build_material_theme_with_options(
                mode,
                Some(effective_seed),
                system_dark,
                density,
                contrast,
            ),
            cx,
        );

        let target_argb = Argb::from_u32(effective_seed);
        if picker_ent.read(cx).argb(cx) != Some(target_argb) {
            picker_ent.update(cx, |state, cx| state.set_argb(target_argb, window, cx));
        }

        // Confirm only after the seed color was actually persisted.
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_set_theme_seed_color(seed_argb).await {
                    Ok(()) => {
                        commands.notify_info(rust_i18n::t!("settings.saved_toast").into_owned())
                    }
                    Err(err) => commands.notify_core_error(&err),
                }
            })
            .detach();
        cx.notify();
    }

    /// Returns the most recent [`HotkeySyncReport`] returned by `update_hotkeys`, if any.
    #[must_use]
    pub fn hotkey_sync_report(&self) -> Option<&HotkeySyncReport> {
        self.general.hotkey_sync_report.as_ref()
    }

    /// Returns the per-action registration error message for `action`, if any.
    #[must_use]
    pub fn hotkey_action_error(&self, action: HotkeyAction) -> Option<&str> {
        self.general
            .hotkey_action_errors
            .get(&action)
            .map(String::as_str)
    }

    /// Returns the general hotkey validation error message, if any.
    #[must_use]
    pub fn hotkeys_form_error(&self) -> Option<&str> {
        self.general.hotkeys_form_error.as_deref()
    }

    /// Returns the hotkey action currently capturing a live keystroke, if any.
    #[must_use]
    pub fn recording_hotkey_action(&self) -> Option<HotkeyAction> {
        self.general.recording_action
    }

    /// Returns the current draft shortcut string for `action` (empty when unbound).
    #[must_use]
    pub fn hotkey_draft(&self, action: HotkeyAction) -> &str {
        self.general
            .hotkey_drafts
            .get(&action)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub(super) fn duplicate_hotkeys(&self) -> Vec<Vec<HotkeyAction>> {
        let mut groups = BTreeMap::<String, Vec<HotkeyAction>>::new();
        for (&action, draft) in &self.general.hotkey_drafts {
            if !draft.is_empty()
                && let Ok(binding) = normalize_hotkey_shortcut(draft)
            {
                groups.entry(binding).or_default().push(action);
            }
        }
        groups
            .into_values()
            .filter(|group| group.len() > 1)
            .collect()
    }

    /// Clears other drafts with the same normalized shortcut, preserving unrelated bindings.
    pub fn keep_only_hotkey(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        if let Some(group) = self
            .duplicate_hotkeys()
            .into_iter()
            .find(|group| group.contains(&action))
        {
            self.general.recording_action = None;
            for other in group {
                if other != action {
                    self.clear_hotkey_draft(other, cx);
                }
            }
        }
    }

    /// Enters live keystroke recording mode for `action` and focuses the recorder pill.
    pub fn start_hotkey_recording(
        &mut self,
        action: HotkeyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let focus = self
            .general
            .ensure_inputs(&settings, window, cx)
            .recorder_focus
            .clone();
        self.general.recording_action = Some(action);
        self.general.hotkeys_form_error = None;
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Cancels any active live keystroke recording without altering the existing draft.
    pub fn cancel_hotkey_recording(&mut self, cx: &mut Context<Self>) {
        if self.general.recording_action.take().is_some() {
            cx.notify();
        }
    }

    /// Clears a single hotkey action's draft binding (must be applied to persist).
    pub fn clear_hotkey_draft(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        if self.general.recording_action == Some(action) {
            self.general.recording_action = None;
        }
        self.general.hotkey_drafts.insert(action, String::new());
        self.general.dirty.set_hotkey_dirty(action, true);
        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.remove(&action);
        cx.notify();
    }

    /// Processes a keystroke while live hotkey recording is active.
    ///
    /// - `Escape` cancels recording and returns `true`.
    /// - A valid modifier + primary key combination stores the formatted shortcut, exits
    ///   recording mode, and returns `true`.
    /// - Standalone modifiers or unsupported keys keep recording active and return `false`.
    pub fn record_hotkey_keystroke(
        &mut self,
        keystroke: &Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(action) = self.general.recording_action else {
            return false;
        };
        if keystroke.key.eq_ignore_ascii_case("escape") || keystroke.key.eq_ignore_ascii_case("esc")
        {
            self.general.recording_action = None;
            cx.notify();
            return true;
        }
        let Some(formatted) = format_recorded_hotkey(keystroke) else {
            return false;
        };
        self.general.hotkey_drafts.insert(action, formatted);
        self.general.dirty.set_hotkey_dirty(action, true);
        self.general.recording_action = None;
        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.remove(&action);
        cx.notify();
        true
    }

    /// Programmatically sets the 5 hotkey drafts (for tests or presets).
    #[allow(clippy::too_many_arguments)]
    pub fn set_hotkey_inputs(
        &mut self,
        toggle_window: &str,
        toggle_system_proxy: &str,
        toggle_tun: &str,
        cycle_proxy_mode: &str,
        restart_kernel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.general.ensure_inputs(&settings, window, cx);
        self.general
            .hotkey_drafts
            .insert(HotkeyAction::ToggleWindow, toggle_window.to_owned());
        self.general.hotkey_drafts.insert(
            HotkeyAction::ToggleSystemProxy,
            toggle_system_proxy.to_owned(),
        );
        self.general
            .hotkey_drafts
            .insert(HotkeyAction::ToggleTun, toggle_tun.to_owned());
        self.general
            .hotkey_drafts
            .insert(HotkeyAction::CycleProxyMode, cycle_proxy_mode.to_owned());
        self.general
            .hotkey_drafts
            .insert(HotkeyAction::RestartKernel, restart_kernel.to_owned());
        for action in ALL_HOTKEY_ACTIONS {
            self.general.dirty.set_hotkey_dirty(action, true);
        }
        self.general.recording_action = None;
        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.clear();
        cx.notify();
    }

    /// Applies the current hotkey form inputs, preserving or overriding `enabled`.
    pub fn apply_hotkeys_with_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.general.ensure_inputs(&settings, window, cx);

        let draft = |action: HotkeyAction| {
            self.general
                .hotkey_drafts
                .get(&action)
                .map(String::as_str)
                .unwrap_or("")
        };
        let mut cfg = HotkeysConfig {
            enabled,
            toggle_window: normalize_optional_text(draft(HotkeyAction::ToggleWindow)),
            toggle_system_proxy: normalize_optional_text(draft(HotkeyAction::ToggleSystemProxy)),
            toggle_tun: normalize_optional_text(draft(HotkeyAction::ToggleTun)),
            cycle_proxy_mode: normalize_optional_text(draft(HotkeyAction::CycleProxyMode)),
            restart_kernel: normalize_optional_text(draft(HotkeyAction::RestartKernel)),
        };

        if let Err(err) = cfg.normalize_and_validate() {
            self.general.hotkeys_form_error = Some(crate::i18n::localize_config_error(&err));
            cx.notify();
            return false;
        }

        self.general.recording_action = None;
        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.clear();
        self.general.hotkeys_saving = true;
        self.general.dirty.clear_hotkeys();
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.update_hotkeys(cfg).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.general.hotkeys_saving = false;
                        match res {
                            Ok(report) => {
                                this.general.hotkey_action_errors.clear();
                                for err in &report.errors {
                                    this.general
                                        .hotkey_action_errors
                                        .insert(err.action, err.message.clone());
                                }
                                let err_count = report.errors.len();
                                this.general.hotkey_sync_report = Some(report);
                                this.general.hotkeys_form_error = None;
                                if err_count == 0 {
                                    this.commands.notify_info(
                                        rust_i18n::t!("settings.hotkeys.saved_toast").into_owned(),
                                    );
                                } else {
                                    this.commands.notify_error(
                                        rust_i18n::t!(
                                            "settings.hotkeys.partial_conflict_toast",
                                            count = err_count
                                        )
                                        .into_owned(),
                                    );
                                }
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.general.hotkeys_form_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Validates, persists, and synchronizes global hotkeys using the current `enabled` state.
    pub fn apply_hotkeys_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let enabled = self.store.read(cx).settings().syncable.hotkeys.enabled;
        self.apply_hotkeys_with_enabled(enabled, window, cx)
    }

    /// Clears all 5 global hotkey bindings and disables global hotkeys.
    pub fn clear_hotkeys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.general.ensure_inputs(&settings, window, cx);
        for action in ALL_HOTKEY_ACTIONS {
            self.general.hotkey_drafts.insert(action, String::new());
        }
        self.general.recording_action = None;
        self.general.dirty.clear_hotkeys();
        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.clear();
        self.general.hotkeys_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.update_hotkeys(HotkeysConfig::default()).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.general.hotkeys_saving = false;
                        match res {
                            Ok(report) => {
                                this.general.hotkey_sync_report = Some(report);
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.hotkeys.cleared_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.general.hotkeys_form_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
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

    fn render_appearance_card(
        &mut self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let Some(seed_color_picker) = self
            .general
            .inputs
            .as_ref()
            .map(|i| i.seed_color_picker.clone())
        else {
            return div().into_any_element();
        };

        let current_mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);

        let mode_view = cx.weak_entity();
        let appearance_selector = ModeButtonGroup::new(
            "settings-theme-mode",
            rust_i18n::t!("settings.appearance.theme_mode").into_owned(),
            [
                ModeOption::new("light", rust_i18n::t!("settings.theme.light").into_owned()).icon(
                    move || {
                        symbol_icon_state(Symbol::LIGHT_MODE, current_mode == AppearanceMode::Light)
                            .size(px(16.0))
                    },
                ),
                ModeOption::new("dark", rust_i18n::t!("settings.theme.dark").into_owned()).icon(
                    move || {
                        symbol_icon_state(Symbol::DARK_MODE, current_mode == AppearanceMode::Dark)
                            .size(px(16.0))
                    },
                ),
                ModeOption::new(
                    "system",
                    rust_i18n::t!("settings.theme.system").into_owned(),
                )
                .icon(move || {
                    symbol_icon_state(
                        Symbol::BRIGHTNESS_AUTO,
                        current_mode == AppearanceMode::System,
                    )
                    .size(px(16.0))
                }),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_mode.as_config_str())
        .on_change(move |selected, window, cx| {
            if let Some(mode) = AppearanceMode::from_config_str(selected.as_ref()) {
                let _ = mode_view.update(cx, |this, cx| {
                    this.apply_theme_mode(mode, window, cx);
                });
            }
        });

        let presets = SEED_COLOR_PRESETS.iter().map(|preset| {
            ColorPickerPreset::new(preset_localized_label(preset), Argb::from_u32(preset.argb))
        });

        let color_picker = ColorPicker::inline(
            "settings-seed-color-picker",
            rust_i18n::t!("settings.accent.label").into_owned(),
            &seed_color_picker,
        )
        .presets(presets)
        .show_presets(true)
        .show_sliders(true)
        .show_hex_input(true)
        .show_alpha(false)
        .colors(ColorPickerColors {
            container: Some(tokens.surface_container_low),
            border: Some(gpui::transparent_black()),
            label: Some(tokens.on_surface),
            supporting: Some(tokens.on_surface_variant),
            selected_ring: Some(tokens.on_surface),
        });

        let reset_seed_view = cx.weak_entity();
        let reset_seed_btn = Button::text(
            "settings-reset-seed-color",
            rust_i18n::t!("settings.accent.reset_default").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |window, cx| {
            let _ = reset_seed_view.update(cx, |this, cx| {
                this.apply_seed_color(None, window, cx);
            });
        });

        let accent_row = setting_content_item(
            "settings-accent-color-row",
            rust_i18n::t!("settings.accent.label").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(260.0))
                        .child(self.target(super::Field::Accent, color_picker)),
                )
                .child(div().flex_none().pt(px(4.0)).child(reset_seed_btn)),
            &tokens,
        );

        let current_density =
            UiDensity::from_config_str(&settings.local.ui_density).unwrap_or_default();
        let density_view = cx.weak_entity();
        let density_selector = ModeButtonGroup::new(
            "settings-ui-density",
            rust_i18n::t!("settings.appearance.ui_density").into_owned(),
            [
                ModeOption::new(
                    "compact",
                    rust_i18n::t!("settings.density.compact").into_owned(),
                ),
                ModeOption::new(
                    "standard",
                    rust_i18n::t!("settings.density.standard").into_owned(),
                ),
                ModeOption::new(
                    "comfortable",
                    rust_i18n::t!("settings.density.comfortable").into_owned(),
                ),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_density.as_config_str())
        .on_change(move |selected, window, cx| {
            if let Some(density) = UiDensity::from_config_str(selected.as_ref()) {
                let _ = density_view.update(cx, |this, cx| {
                    this.apply_ui_density(density, window, cx);
                });
            }
        });

        let commands = self.commands.clone();
        let contrast = ModeButtonGroup::new(
            "settings-contrast",
            rust_i18n::t!("settings.appearance.contrast").into_owned(),
            [
                ModeOption::new(
                    "system",
                    rust_i18n::t!("settings.theme.system").into_owned(),
                ),
                ModeOption::new(
                    "high",
                    rust_i18n::t!("settings.appearance.high").into_owned(),
                ),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(if settings.local.high_contrast {
            "high"
        } else {
            "system"
        })
        .on_change(move |selected, _, _| commands.set_high_contrast(selected.as_ref() == "high"));

        let commands = self.commands.clone();
        let reset = Button::text(
            "settings-reset-appearance",
            rust_i18n::t!("settings.appearance.reset").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .disabled(
            !settings.local.high_contrast
                && current_density == UiDensity::Standard
                && settings.syncable.theme_mode == "system"
                && settings.syncable.theme_seed_color.is_none(),
        )
        .on_activate(move |_, _| commands.reset_appearance());

        let section = ListSection::segmented("settings-appearance-list")
            .item(setting_control_item(
                "settings-theme-mode-row",
                rust_i18n::t!("settings.appearance.theme_mode").into_owned(),
                self.target(super::Field::Theme, appearance_selector),
                &tokens,
            ))
            .item(setting_control_item(
                "settings-ui-density-row",
                rust_i18n::t!("settings.appearance.ui_density").into_owned(),
                self.target(super::Field::Density, density_selector),
                &tokens,
            ))
            .item(setting_control_item(
                "settings-contrast-row",
                rust_i18n::t!("settings.appearance.contrast").into_owned(),
                self.target(super::Field::Contrast, contrast),
                &tokens,
            ))
            .item(accent_row);

        editorial_list_section(
            rust_i18n::t!("settings.appearance.title").into_owned(),
            Some(self.target(super::Field::ResetAppearance, reset)),
            section,
        )
        .into_any_element()
    }

    fn render_language_startup_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let local = &settings.local;

        let current_locale =
            crate::i18n::AppLocale::from_config_str(&syncable.locale).unwrap_or_default();
        let locale_commands = self.commands.clone();
        let locale_selector = ModeButtonGroup::new(
            "settings-locale",
            rust_i18n::t!("settings.general.language").into_owned(),
            [
                ModeOption::new("zh-CN", rust_i18n::t!("settings.locale.zh_cn").into_owned()),
                ModeOption::new("en-US", rust_i18n::t!("settings.locale.en_us").into_owned()),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_locale.as_config_str())
        .on_change(move |selected, _, cx| {
            if let Some(locale) = crate::i18n::AppLocale::from_config_str(selected.as_ref()) {
                let tag = locale.as_config_str();
                crate::i18n::apply_locale(tag);
                crate::i18n::sync_editor_labels(cx);
                crate::i18n::sync_material_strings(cx);
                locale_commands.set_locale(tag);
                cx.refresh_windows();
            }
        });

        let autolaunch_commands = self.commands.clone();
        let auto_launch_row = setting_switch_tile(
            "settings-auto-launch",
            rust_i18n::t!("settings.machine.auto_launch").into_owned(),
            local.auto_launch,
            false,
            &tokens,
            move |enabled, _, _| {
                autolaunch_commands.set_auto_launch(enabled);
            },
        );

        let silent_commands = self.commands.clone();
        let silent_start_row = setting_switch_tile(
            "settings-silent-start",
            rust_i18n::t!("settings.machine.silent_start").into_owned(),
            local.silent_start,
            false,
            &tokens,
            move |enabled, _, _| {
                silent_commands.set_silent_start(enabled);
            },
        );

        let confirm_exit_commands = self.commands.clone();
        let confirm_on_exit_row = setting_switch_tile(
            "settings-confirm-on-exit",
            rust_i18n::t!("settings.machine.confirm_on_exit").into_owned(),
            syncable.confirm_on_exit,
            false,
            &tokens,
            move |enabled, _, _| {
                confirm_exit_commands.set_confirm_on_exit(enabled);
            },
        );

        let section = ListSection::segmented("settings-general-list")
            .item(setting_control_item(
                "settings-locale-row",
                rust_i18n::t!("settings.general.language").into_owned(),
                self.target(super::Field::Language, locale_selector),
                &tokens,
            ))
            .item(self.target_switch(super::Field::AutoLaunch, auto_launch_row))
            .item(self.target_switch(super::Field::SilentStart, silent_start_row))
            .item(self.target_switch(super::Field::ConfirmExit, confirm_on_exit_row));

        editorial_list_section(
            rust_i18n::t!("settings.general.title").into_owned(),
            None,
            section,
        )
    }

    fn render_hotkeys_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono = mono_font_family(cx);
        let hotkeys = &settings.syncable.hotkeys;
        let Some(inputs) = self.general.inputs.as_ref() else {
            return div().into_any_element();
        };
        let recorder_focus = inputs.recorder_focus.clone();

        let hotkeys_enable_label: SharedString = rust_i18n::t!("settings.hotkeys.enabled")
            .into_owned()
            .into();
        let switch_view = cx.weak_entity();
        let hotkeys_switch = Switch::new(
            "settings-hotkeys-enabled",
            hotkeys_enable_label.clone(),
            hotkeys.enabled,
        )
        .show_label(false)
        .checked_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
        .on_change(move |enabled, window, cx| {
            let _ = switch_view.update(cx, |this, cx| {
                this.apply_hotkeys_with_enabled(enabled, window, cx);
            });
        });

        let mut revealed_list = ListSection::segmented("settings-hotkeys-form-list");
        let duplicates = self.duplicate_hotkeys();

        for action in ALL_HOTKEY_ACTIONS {
            let slug = hotkey_action_id_slug(action);
            let label = rust_i18n::t!(hotkey_action_label_key(action)).into_owned();
            let draft = self.hotkey_draft(action).trim().to_owned();
            let is_recording = self.general.recording_action == Some(action);
            let action_error = self.hotkey_action_error(action).map(str::to_owned);

            let mut shortcut_pill = div()
                .id(SharedString::from(format!("settings-hotkey-pill-{slug}")))
                .min_w(px(172.0))
                .px(px(14.0))
                .py(px(6.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .font_family(mono.clone());

            if is_recording {
                let key_view = cx.weak_entity();
                shortcut_pill = shortcut_pill
                    .track_focus(&recorder_focus)
                    .key_context(HOTKEY_RECORDER_KEY_CONTEXT)
                    .bg(tokens.primary_container)
                    .on_key_down(move |ev: &KeyDownEvent, _window, cx| {
                        let _ = key_view.update(cx, |this, cx| {
                            this.record_hotkey_keystroke(&ev.keystroke, cx);
                        });
                        cx.stop_propagation();
                    })
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("settings.hotkeys.recording_prompt").into_owned(),
                        )
                        .emphasized(true)
                        .color_override(tokens.on_primary_container),
                    );
            } else if draft.is_empty() {
                shortcut_pill = shortcut_pill.bg(tokens.surface_container_high).child(
                    Text::label_medium(rust_i18n::t!("settings.hotkeys.not_set").into_owned())
                        .color_override(tokens.on_surface_variant),
                );
            } else {
                shortcut_pill = shortcut_pill.bg(tokens.surface_container_highest).child(
                    Text::label_medium(draft.clone())
                        .emphasized(true)
                        .color_override(tokens.on_surface),
                );
            }

            let record_view = cx.weak_entity();
            let record_btn = if is_recording {
                Button::tonal(
                    SharedString::from(format!("settings-hotkey-record-{slug}")),
                    rust_i18n::t!("settings.hotkeys.cancel_record").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .leading_icon(symbol_icon(Symbol::CLOSE))
                .on_activate(move |_, cx| {
                    let _ = record_view.update(cx, |this, cx| {
                        this.cancel_hotkey_recording(cx);
                    });
                })
            } else {
                Button::tonal(
                    SharedString::from(format!("settings-hotkey-record-{slug}")),
                    rust_i18n::t!("settings.hotkeys.record").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .leading_icon(symbol_icon(Symbol::KEYBOARD))
                .disabled(self.general.hotkeys_saving)
                .on_activate(move |window, cx| {
                    let _ = record_view.update(cx, |this, cx| {
                        this.start_hotkey_recording(action, window, cx);
                    });
                })
            };

            let clear_one_view = cx.weak_entity();
            let clear_one_btn = Button::text(
                SharedString::from(format!("settings-hotkey-clear-{slug}")),
                rust_i18n::t!("settings.hotkeys.clear_one").into_owned(),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(self.general.hotkeys_saving || (draft.is_empty() && !is_recording))
            .on_activate(move |_, cx| {
                let _ = clear_one_view.update(cx, |this, cx| {
                    this.clear_hotkey_draft(action, cx);
                });
            });

            let mut label_col = div()
                .flex_1()
                .min_w(px(160.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    Text::body_medium(label.clone())
                        .emphasized(true)
                        .color(ColorRole::OnSurface),
                );
            if let Some(other) = duplicates
                .iter()
                .find(|group| group.contains(&action))
                .and_then(|group| group.iter().copied().find(|&other| other != action))
            {
                let keep_view = cx.weak_entity();
                let message = rust_i18n::t!(
                    "settings.hotkeys.duplicate",
                    action = rust_i18n::t!(hotkey_action_label_key(other))
                )
                .into_owned();
                label_col = label_col.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            validation_error_pill(message).id(SharedString::from(format!(
                                "settings-hotkey-duplicate-{slug}"
                            ))),
                        )
                        .child(
                            Button::tonal(
                                SharedString::from(format!("settings-hotkey-keep-{slug}")),
                                rust_i18n::t!("settings.hotkeys.keep_only").into_owned(),
                            )
                            .size(ControlSize::ExtraSmall)
                            .disabled(self.general.hotkeys_saving)
                            .on_activate(move |_, cx| {
                                let _ = keep_view.update(cx, |this, cx| {
                                    this.keep_only_hotkey(action, cx);
                                });
                            }),
                        ),
                );
            } else if let Some(err) = action_error {
                label_col = label_col.child(
                    validation_error_pill(err)
                        .id(SharedString::from(format!("settings-hotkey-error-{slug}"))),
                );
            } else if !draft.is_empty()
                && let Ok(spec) = HotkeySpec::parse(&draft)
                && let Some(warning) = spec.conflict_warning()
            {
                let warning_label = match warning {
                    HotkeyConflictWarning::WindowsReserved(_) => {
                        rust_i18n::t!("settings.hotkeys.conflict_windows_reserved").into_owned()
                    }
                    HotkeyConflictWarning::ImeShortcut(_) => {
                        rust_i18n::t!("settings.hotkeys.conflict_ime").into_owned()
                    }
                    HotkeyConflictWarning::InAppShortcut(_) => {
                        rust_i18n::t!("settings.hotkeys.conflict_in_app").into_owned()
                    }
                };
                label_col = label_col.child(
                    TonalPill::new(warning_label)
                        .id(SharedString::from(format!(
                            "settings-hotkey-conflict-{slug}"
                        )))
                        .tone(TonalPillTone::Warning)
                        .leading_icon(symbol_icon(Symbol::WARNING).size(px(13.0))),
                );
            }

            let row_item = setting_content_item(
                SharedString::from(format!("settings-hotkey-row-{slug}")),
                label,
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(label_col)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(shortcut_pill)
                            .child(record_btn)
                            .child(clear_one_btn),
                    ),
                &tokens,
            )
            .selected(is_recording);

            revealed_list = revealed_list.item(row_item);
        }

        let apply_view = cx.weak_entity();
        let apply_busy = self.general.hotkeys_saving;
        let apply_btn = Button::filled(
            "settings-hotkeys-apply",
            rust_i18n::t!("settings.hotkeys.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(apply_busy)
        .disabled(!duplicates.is_empty())
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_hotkeys_form(window, cx);
            });
        });

        let clear_view = cx.weak_entity();
        let clear_btn = Button::tonal(
            "settings-hotkeys-clear",
            rust_i18n::t!("settings.hotkeys.clear_all").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DELETE_SWEEP))
        .disabled(self.general.hotkeys_saving)
        .on_activate(move |window, cx| {
            let _ = clear_view.update(cx, |this, cx| {
                this.clear_hotkeys(window, cx);
            });
        });

        let mut action_content = div().w_full().flex().flex_col();
        if let Some(err) = self.general.hotkeys_form_error.as_ref() {
            action_content = action_content.child(
                div().pb(px(10.0)).child(
                    tonal_banner("settings-hotkeys-error", err.clone(), SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                ),
            );
        }
        action_content = action_content.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(clear_btn)
                .child(apply_btn),
        );

        revealed_list = revealed_list.item(setting_content_item(
            "settings-hotkeys-actions-row",
            rust_i18n::t!("settings.hotkeys.apply").into_owned(),
            action_content,
            &tokens,
        ));

        let toggle_view = cx.weak_entity();
        let hotkeys_collapsible = editorial_collapsible(
            "settings-hotkeys-collapsible",
            hotkeys_enable_label.clone(),
            hotkeys.enabled,
        )
        .header_content(
            Text::title_small(hotkeys_enable_label)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        )
        .show_indicator(false)
        .trailing(self.target(super::Field::Hotkeys, hotkeys_switch))
        .colors(editorial_collapsible_colors(&tokens))
        .content_padding(LogicalEdges::new(4.0, 10.0, 10.0, 10.0))
        .content(revealed_list)
        .on_open_change(move |enabled, window, cx| {
            let _ = toggle_view.update(cx, |this, cx| {
                this.apply_hotkeys_with_enabled(enabled, window, cx);
            });
        });

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div().px(px(4.0)).child(
                    EditorialHeader::new(rust_i18n::t!("settings.hotkeys.title").into_owned())
                        .section(),
                ),
            )
            .child(hotkeys_collapsible)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;
    use verve_core::sys::HotkeySpec;

    fn ks(key: &str, control: bool, alt: bool, shift: bool, platform: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                shift,
                platform,
                function: false,
            },
            key: key.to_owned(),
            key_char: None,
        }
    }

    #[test]
    fn formats_recorded_hotkeys_in_canonical_spec_order() {
        let cases = [
            (ks("v", true, false, true, false), Some("Ctrl+Shift+V")),
            (ks("p", true, true, false, false), Some("Ctrl+Alt+P")),
            (ks("f5", false, true, true, true), Some("Win+Alt+Shift+F5")),
            (ks("1", true, false, false, false), Some("Ctrl+1")),
            (
                ks("space", true, true, false, false),
                Some("Ctrl+Alt+Space"),
            ),
            (
                ks("arrowup", true, false, true, false),
                Some("Ctrl+Shift+Up"),
            ),
            (ks("-", true, true, false, false), Some("Ctrl+Alt+Minus")),
            (ks("+", true, false, false, false), Some("Ctrl+Plus")),
            (ks("plus", true, true, false, false), Some("Ctrl+Alt+Plus")),
            (ks("f13", true, false, false, false), Some("Ctrl+F13")),
            (ks("f24", true, false, true, false), Some("Ctrl+Shift+F24")),
        ];
        for (input, expected) in cases {
            let formatted = format_recorded_hotkey(&input);
            assert_eq!(formatted.as_deref(), expected);
            if let Some(ref s) = formatted {
                assert!(
                    HotkeySpec::parse(s).is_ok(),
                    "formatted hotkey `{s}` must be accepted by HotkeySpec::parse"
                );
            }
        }
    }

    #[test]
    fn every_recorder_token_passes_both_hotkey_spec_and_hotkeys_config_validation() {
        let mut raw_keys: Vec<String> = Vec::new();
        raw_keys.extend(('a'..='z').map(|c| c.to_string()));
        raw_keys.extend(('0'..='9').map(|c| c.to_string()));
        raw_keys.extend((1u8..=24).map(|n| format!("f{n}")));
        raw_keys.extend(
            [
                " ",
                "space",
                "spacebar",
                "tab",
                "enter",
                "return",
                "backspace",
                "bs",
                "delete",
                "del",
                "insert",
                "ins",
                "home",
                "end",
                "pageup",
                "pgup",
                "pagedown",
                "pgdn",
                "pgdown",
                "up",
                "arrowup",
                "down",
                "arrowdown",
                "left",
                "arrowleft",
                "right",
                "arrowright",
                "-",
                "minus",
                "hyphen",
                "=",
                "equal",
                "equals",
                "+",
                "plus",
                "[",
                "bracketleft",
                "lbracket",
                "]",
                "bracketright",
                "rbracket",
                "\\",
                "backslash",
                ";",
                "semicolon",
                "'",
                "quote",
                "apostrophe",
                ",",
                "comma",
                ".",
                "period",
                "dot",
                "/",
                "slash",
                "`",
                "backquote",
                "grave",
                "tilde",
            ]
            .into_iter()
            .map(str::to_owned),
        );

        for raw in raw_keys {
            let formatted = format_recorded_hotkey(&ks(&raw, true, true, false, false))
                .unwrap_or_else(|| panic!("recorder should accept key token `{raw}`"));
            let spec = HotkeySpec::parse(&formatted).unwrap_or_else(|err| {
                panic!(
                    "HotkeySpec::parse rejected recorder output `{formatted}` (from `{raw}`): {err}"
                )
            });
            assert_eq!(spec.to_canonical_string(), formatted);

            let mut cfg = HotkeysConfig {
                enabled: true,
                toggle_window: Some(formatted.clone()),
                ..HotkeysConfig::default()
            };
            cfg.normalize_and_validate().unwrap_or_else(|err| {
                panic!(
                    "HotkeysConfig::normalize_and_validate rejected recorder output `{formatted}` (from `{raw}`): {err}"
                )
            });
            assert_eq!(cfg.toggle_window.as_deref(), Some(formatted.as_str()));
        }
    }

    #[test]
    fn ignores_escape_standalone_modifiers_and_unmodified_keys() {
        assert_eq!(
            format_recorded_hotkey(&ks("escape", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("escape", true, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("control", true, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("shift", true, false, true, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("alt", false, true, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("platform", false, false, false, true)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("v", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("f1", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("", true, false, false, false)),
            None
        );
    }
}
