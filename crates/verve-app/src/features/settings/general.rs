//! General & Appearance settings category: scoped form state, theme mode, Material 3
//! dynamic accent seed presets & custom HEX input, UI language, compact grouped startup
//! toggles, and progressive-disclosure global hotkeys (collapsed when disabled).

use std::collections::BTreeMap;

use gpui::{
    AccessibleAction, App, AppContext, Context, ElementId, Entity, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, Keystroke, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, WindowAppearance, div,
    prelude::FluentBuilder, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt;
use gpui_material::foundation::color as argb_to_hsla;
use gpui_material::theme::{Argb, ColorRole};
use gpui_material::{
    Button, ControlSize, SemanticTone, Text, TextFieldEvent, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::HotkeysConfig;
use verve_core::sys::{HotkeyAction, HotkeySyncReport};
use verve_core::{Revision, SettingsSlice};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, DisclosureReveal, ModeButtonGroup, ModeOption, MorphLoader,
    SEED_COLOR_PRESETS, SegmentedGroup, SegmentedRow, ThemeSeedPreset, apply_theme,
    build_material_theme, format_hex_seed_color, mono_font_family, parse_hex_seed_color,
    theme_tokens,
};

use super::validators::{normalize_optional_text, sync_single_input};
use super::{
    SettingsView, editorial_text_field, locale_group_id, setting_choice_row, setting_switch_row,
    settings_section, tonal_banner, validation_error_pill,
};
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
    let raw_key = keystroke.key.trim();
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
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=12).contains(n))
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
    pub(super) seed_hex: bool,
    pub(super) hotkey_toggle_window: bool,
    pub(super) hotkey_toggle_system_proxy: bool,
    pub(super) hotkey_toggle_tun: bool,
    pub(super) hotkey_cycle_proxy_mode: bool,
    pub(super) hotkey_restart_kernel: bool,
}

impl GeneralDirty {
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
    pub(super) custom_seed_hex: Entity<TextFieldState>,
    pub(super) recorder_focus: FocusHandle,
    pub(super) swatch_focuses: Vec<FocusHandle>,
    _subs: Vec<Subscription>,
}

#[derive(Clone, Copy)]
struct PreviewSwatchCache {
    key: (u32, AppearanceMode, bool),
    colors: (Hsla, Hsla, Hsla),
}

/// Scoped form state for the General & Appearance settings category.
#[derive(Default)]
pub(super) struct GeneralSectionState {
    inputs: Option<GeneralInputs>,
    pub(super) dirty: GeneralDirty,
    pub(super) seed_hex_error: Option<String>,
    pub(super) hotkey_drafts: BTreeMap<HotkeyAction, String>,
    pub(super) recording_action: Option<HotkeyAction>,
    pub(super) hotkeys_saving: bool,
    pub(super) hotkeys_form_error: Option<String>,
    pub(super) hotkey_sync_report: Option<HotkeySyncReport>,
    pub(super) hotkey_action_errors: BTreeMap<HotkeyAction, String>,
    preview_swatch_cache: Option<PreviewSwatchCache>,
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
        let seed_hex = format_hex_seed_color(active_seed);

        if self.inputs.is_none() {
            let custom_seed_hex = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(seed_hex)
                    .placeholder(
                        rust_i18n::t!("settings.accent.custom_hex_placeholder").into_owned(),
                    )
            });
            let recorder_focus = cx.focus_handle();
            let swatch_focuses = (0..SEED_COLOR_PRESETS.len())
                .map(|_| cx.focus_handle())
                .collect();

            for action in ALL_HOTKEY_ACTIONS {
                self.hotkey_drafts.insert(
                    action,
                    hotkey_value_in_config(&syncable.hotkeys, action).to_owned(),
                );
            }

            let subs = vec![
                cx.subscribe(&custom_seed_hex, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.general.dirty.seed_hex = true;
                        this.general.seed_hex_error = None;
                        cx.notify();
                    }
                }),
            ];

            self.synced_revision = settings.revision;
            return self.inputs.insert(GeneralInputs {
                custom_seed_hex,
                recorder_focus,
                swatch_focuses,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            sync_single_input(
                &inputs.custom_seed_hex,
                self.dirty.seed_hex,
                &seed_hex,
                window,
                cx,
            );
            for action in ALL_HOTKEY_ACTIONS {
                if !self.dirty.is_hotkey_dirty(action) {
                    self.hotkey_drafts.insert(
                        action,
                        hotkey_value_in_config(&syncable.hotkeys, action).to_owned(),
                    );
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
    /// Returns the inline validation error for the custom HEX seed color, if any.
    pub fn seed_hex_error(&self) -> Option<&str> {
        self.general.seed_hex_error.as_deref()
    }

    /// Updates the custom HEX seed color draft input programmatically.
    pub fn set_custom_seed_hex_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .general
            .ensure_inputs(&settings, window, cx)
            .custom_seed_hex
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.general.dirty.seed_hex = true;
        self.general.seed_hex_error = None;
        cx.notify();
    }

    /// Applies an [`AppearanceMode`] live and persists it through [`crate::bridge::CommandDispatcher`].
    pub fn apply_theme_mode(&self, mode: AppearanceMode, cx: &mut App) {
        let syncable = self.store.read(cx).settings().syncable.clone();
        let active_seed = syncable.theme_seed_color.or(Some(DEFAULT_SEED_ARGB));
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        apply_theme(build_material_theme(mode, active_seed, system_dark), cx);
        self.commands.set_theme_mode(mode.as_config_str());
    }

    /// Applies an optional ARGB dynamic seed color live, syncs the HEX input, and persists it.
    pub fn apply_seed_color(
        &mut self,
        seed_argb: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let hex_ent = self
            .general
            .ensure_inputs(&settings, window, cx)
            .custom_seed_hex
            .clone();
        let syncable = &settings.syncable;
        let mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let effective_seed = seed_argb.unwrap_or(DEFAULT_SEED_ARGB);

        apply_theme(
            build_material_theme(mode, Some(effective_seed), system_dark),
            cx,
        );

        hex_ent.update(cx, |state, cx| {
            state.set_value(format_hex_seed_color(effective_seed), window, cx)
        });
        self.general.seed_hex_error = None;
        self.general.dirty.seed_hex = false;

        // Confirm only after the seed color was actually persisted.
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_set_theme_seed_color(seed_argb).await {
                    Ok(()) => {
                        commands.notify_info(rust_i18n::t!("settings.saved_toast").into_owned())
                    }
                    Err(err) => commands.notify_error(err.to_string()),
                }
            })
            .detach();
        cx.notify();
    }

    /// Validates the custom HEX seed color input, applies it live, and persists it.
    pub fn apply_custom_seed_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let settings = self.store.read(cx).settings().clone();
        let hex_ent = self
            .general
            .ensure_inputs(&settings, window, cx)
            .custom_seed_hex
            .clone();

        let raw = hex_ent.read(cx).value();
        let Some(argb) = parse_hex_seed_color(raw.as_ref()) else {
            self.general.seed_hex_error =
                Some(rust_i18n::t!("settings.accent.custom_hex_invalid").into_owned());
            cx.notify();
            return false;
        };

        self.apply_seed_color(Some(argb), window, cx);
        true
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
        self.general.hotkey_action_errors.remove(&action);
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
            self.general.hotkeys_form_error = Some(err.to_string());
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
                                let msg = err.to_string();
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
                                let msg = err.to_string();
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
        let Some((custom_seed_hex, swatch_focuses)) = self
            .general
            .inputs
            .as_ref()
            .map(|i| (i.custom_seed_hex.clone(), i.swatch_focuses.clone()))
        else {
            return div().into_any_element();
        };

        let current_mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let active_seed = syncable.theme_seed_color.unwrap_or(DEFAULT_SEED_ARGB);

        let mode_view = cx.weak_entity();
        let appearance_selector = ModeButtonGroup::new(
            locale_group_id("settings-theme-mode"),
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
        .on_change(move |selected, _, cx| {
            if let Some(mode) = AppearanceMode::from_config_str(selected.as_ref()) {
                let _ = mode_view.update(cx, |this, cx| {
                    this.apply_theme_mode(mode, cx);
                });
            }
        });

        let swatch_group_id = ElementId::from("settings-seed-swatches");
        let mut swatch_buttons = div()
            .id(swatch_group_id.clone())
            .role(Role::Group)
            .aria_label(rust_i18n::t!("settings.accent.label").into_owned())
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.0));

        for (idx, preset) in SEED_COLOR_PRESETS.iter().enumerate() {
            let is_selected = preset.argb == active_seed;
            let swatch_color = argb_to_hsla(Argb::from_u32(preset.argb));
            let localized_name = preset_localized_label(preset);
            let chip_id = ElementId::from((swatch_group_id.clone(), SharedString::from(preset.id)));
            let activate_id = ElementId::from((chip_id, "activate"));
            let swatch_view = cx.weak_entity();
            let swatch_view_key = swatch_view.clone();
            let swatch_view_a11y = swatch_view.clone();
            let swatch_focus = swatch_focuses.get(idx).cloned();
            let swatch_focus_a11y = swatch_focus.clone();
            let preset_argb = preset.argb;
            let ring_color = tokens.on_surface;

            let circle = div()
                .id(activate_id)
                .role(Role::CheckBox)
                .aria_label(localized_name.clone())
                .aria_toggled(if is_selected {
                    gpui::accesskit::Toggled::True
                } else {
                    gpui::accesskit::Toggled::False
                })
                .when_some(swatch_focus, |el, focus| el.track_focus(&focus))
                .size(px(30.0))
                .rounded_full()
                .cursor_pointer()
                .p(px(2.0))
                .border_2()
                .border_color(if is_selected {
                    ring_color
                } else {
                    gpui::transparent_black()
                })
                .hover(move |s| {
                    if is_selected {
                        s.border_color(ring_color)
                    } else {
                        s.border_color(ring_color.opacity(0.45))
                    }
                })
                .flex()
                .items_center()
                .justify_center()
                .on_click(move |_, window, cx| {
                    let _ = swatch_view.update(cx, |this, cx| {
                        this.apply_seed_color(Some(preset_argb), window, cx);
                    });
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        let _ = swatch_view_key.update(cx, |this, cx| {
                            this.apply_seed_color(Some(preset_argb), window, cx);
                        });
                        cx.stop_propagation();
                    }
                })
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    if let Some(focus) = swatch_focus_a11y.as_ref() {
                        focus.focus(window, cx);
                    }
                    let _ = swatch_view_a11y.update(cx, |this, cx| {
                        this.apply_seed_color(Some(preset_argb), window, cx);
                    });
                })
                .child(
                    div()
                        .size_full()
                        .rounded_full()
                        .bg(swatch_color)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(is_selected, |el| {
                            el.child(
                                symbol_icon(Symbol::CHECK)
                                    .size(px(14.0))
                                    .color_override(gpui::white()),
                            )
                        }),
                );

            #[cfg(any(test, feature = "test-support"))]
            let circle = circle.test_support();

            swatch_buttons = swatch_buttons.child(Tooltip::plain(
                ElementId::from((
                    ElementId::from("settings-seed-swatch-tip"),
                    SharedString::from(preset.id),
                )),
                circle,
                localized_name,
            ));
        }

        #[cfg(any(test, feature = "test-support"))]
        let swatch_buttons = swatch_buttons.test_support();

        let swatches_row = SegmentedRow::new().child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    Text::title_small(rust_i18n::t!("settings.accent.label").into_owned())
                        .emphasized(true)
                        .color(ColorRole::OnSurface),
                )
                .child(swatch_buttons),
        );

        let draft_hex = custom_seed_hex.read(cx).value();
        let preview_argb = parse_hex_seed_color(draft_hex.as_ref()).unwrap_or(active_seed);
        let (preview_primary, preview_primary_container, preview_secondary_container) =
            if preview_argb == active_seed {
                (
                    tokens.primary,
                    tokens.primary_container,
                    tokens.secondary_container,
                )
            } else {
                let cache_key = (preview_argb, current_mode, tokens.is_dark);
                if let Some(cached) = self.general.preview_swatch_cache
                    && cached.key == cache_key
                {
                    cached.colors
                } else {
                    let preview_theme =
                        build_material_theme(current_mode, Some(preview_argb), tokens.is_dark);
                    let preview_tokens = verve_ui_kit::ThemeTokens::from_theme(&preview_theme);
                    let colors = (
                        preview_tokens.primary,
                        preview_tokens.primary_container,
                        preview_tokens.secondary_container,
                    );
                    self.general.preview_swatch_cache = Some(PreviewSwatchCache {
                        key: cache_key,
                        colors,
                    });
                    colors
                }
            };

        let tonal_preview = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded_full()
            .bg(tokens.surface_container_high)
            .child(div().size(px(14.0)).rounded_full().bg(preview_primary))
            .child(
                div()
                    .size(px(14.0))
                    .rounded_full()
                    .bg(preview_primary_container),
            )
            .child(
                div()
                    .size(px(14.0))
                    .rounded_full()
                    .bg(preview_secondary_container),
            );

        let hex_field = editorial_text_field(
            "settings-custom-seed-hex",
            rust_i18n::t!("settings.accent.custom_hex_label").into_owned(),
            &custom_seed_hex,
            &tokens,
        )
        .show_label(false)
        .invalid(self.general.seed_hex_error.is_some());

        let apply_hex_view = cx.weak_entity();
        let apply_hex_btn = Button::tonal(
            "settings-apply-seed-hex",
            rust_i18n::t!("settings.accent.apply_color").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .on_activate(move |window, cx| {
            let _ = apply_hex_view.update(cx, |this, cx| {
                this.apply_custom_seed_hex(window, cx);
            });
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

        let mut custom_hex_row = SegmentedRow::new().child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Text::title_small(
                                rust_i18n::t!("settings.accent.custom_hex_label").into_owned(),
                            )
                            .emphasized(true)
                            .color(ColorRole::OnSurface),
                        )
                        .child(tonal_preview),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().w(px(148.0)).max_w_full().child(hex_field))
                        .child(apply_hex_btn)
                        .child(reset_seed_btn),
                ),
        );
        if let Some(err) = self.general.seed_hex_error.as_ref() {
            custom_hex_row =
                custom_hex_row.child(div().pt(px(8.0)).child(validation_error_pill(err.clone())));
        }

        let group = SegmentedGroup::new()
            .row(setting_choice_row(
                rust_i18n::t!("settings.appearance.theme_mode").into_owned(),
                appearance_selector,
            ))
            .row(swatches_row)
            .row(custom_hex_row);

        settings_section(
            rust_i18n::t!("settings.appearance.title").into_owned(),
            None,
            group,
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
            locale_group_id("settings-locale"),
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
                locale_commands.set_locale(tag);
                cx.refresh_windows();
            }
        });

        let autolaunch_commands = self.commands.clone();
        let auto_launch_row = setting_switch_row(
            "settings-auto-launch",
            rust_i18n::t!("settings.machine.auto_launch").into_owned(),
            local.auto_launch,
            false,
            move |enabled, _, _| {
                autolaunch_commands.set_auto_launch(enabled);
            },
        );

        let silent_commands = self.commands.clone();
        let silent_start_row = setting_switch_row(
            "settings-silent-start",
            rust_i18n::t!("settings.machine.silent_start").into_owned(),
            local.silent_start,
            false,
            move |enabled, _, _| {
                silent_commands.set_silent_start(enabled);
            },
        );

        let confirm_exit_commands = self.commands.clone();
        let confirm_on_exit_row = setting_switch_row(
            "settings-confirm-on-exit",
            rust_i18n::t!("settings.machine.confirm_on_exit").into_owned(),
            syncable.confirm_on_exit,
            false,
            move |enabled, _, _| {
                confirm_exit_commands.set_confirm_on_exit(enabled);
            },
        );

        let group = SegmentedGroup::new()
            .row(setting_choice_row(
                rust_i18n::t!("settings.general.language").into_owned(),
                locale_selector,
            ))
            .row(auto_launch_row)
            .row(silent_start_row)
            .row(confirm_on_exit_row);

        settings_section(
            rust_i18n::t!("settings.general.title").into_owned(),
            None,
            group,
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

        let toggle_view = cx.weak_entity();
        let enable_row = setting_switch_row(
            "settings-hotkeys-enabled",
            rust_i18n::t!("settings.hotkeys.enabled").into_owned(),
            hotkeys.enabled,
            false,
            move |enabled, window, cx| {
                let _ = toggle_view.update(cx, |this, cx| {
                    this.apply_hotkeys_with_enabled(enabled, window, cx);
                });
            },
        )
        .id("settings-hotkeys-enable-row")
        .expanded(hotkeys.enabled);

        let enable_group = SegmentedGroup::new().row(enable_row);

        // Progressive disclosure: collapse all 5 hotkey recorders when global hotkeys are disabled.
        if !hotkeys.enabled {
            return settings_section(
                rust_i18n::t!("settings.hotkeys.title").into_owned(),
                None,
                enable_group,
            )
            .into_any_element();
        }

        let mut revealed_group = SegmentedGroup::new();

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
                    Text::body_medium(label)
                        .emphasized(true)
                        .color(ColorRole::OnSurface),
                );
            if let Some(err) = action_error {
                label_col = label_col.child(validation_error_pill(err));
            }

            revealed_group = revealed_group.row(
                SegmentedRow::new()
                    .id(SharedString::from(format!("settings-hotkey-row-{slug}")))
                    .selected(is_recording)
                    .child(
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
                    ),
            );
        }

        let apply_view = cx.weak_entity();
        let apply_label = rust_i18n::t!("settings.hotkeys.apply").into_owned();
        let apply_busy = self.general.hotkeys_saving;
        let apply_btn = Button::filled("settings-hotkeys-apply", apply_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if apply_busy {
                MorphLoader::new("settings-hotkeys-saving-loader", apply_label)
                    .size(px(16.0))
                    .color(tokens.on_primary)
                    .into_any_element()
            } else {
                symbol_icon(Symbol::CHECK).into_any_element()
            })
            .disabled(apply_busy)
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

        let mut action_row = SegmentedRow::new();
        if let Some(err) = self.general.hotkeys_form_error.as_ref() {
            action_row = action_row.child(
                div().pb(px(10.0)).child(
                    tonal_banner("settings-hotkeys-error", err.clone(), SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                ),
            );
        }
        action_row = action_row.child(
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

        revealed_group = revealed_group.row(action_row);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(settings_section(
                rust_i18n::t!("settings.hotkeys.title").into_owned(),
                None,
                enable_group,
            ))
            .child(DisclosureReveal::new(
                "settings-hotkeys-reveal",
                revealed_group,
            ))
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
