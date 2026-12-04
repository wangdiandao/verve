//! General & Appearance settings category: scoped form state, theme mode, Material 3
//! dynamic accent seed presets & custom HEX input, UI language, compact grouped startup
//! toggles, and progressive-disclosure global hotkeys (collapsed when disabled).

use std::collections::BTreeMap;

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Subscription, Window, WindowAppearance, div, prelude::FluentBuilder, px,
};
use gpui_material::foundation::color as argb_to_hsla;
use gpui_material::theme::Argb;
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ChipGroup, ChipGroupItem,
    ChipGroupSelection, ControlSize, SemanticTone, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::HotkeysConfig;
use verve_core::sys::{HotkeyAction, HotkeySyncReport};
use verve_core::{Revision, SettingsSlice};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, SEED_COLOR_PRESETS, SectionCard, SwitchGroup, SwitchRow,
    ThemeSeedPreset, apply_theme, build_material_theme, format_hex_seed_color,
    parse_hex_seed_color, segmented_group, theme_tokens,
};

use super::SettingsView;
use super::validators::{normalize_optional_text, sync_single_input};
use crate::shell::nav::symbol_icon;

#[derive(Debug, Default)]
pub(super) struct GeneralDirty {
    pub(super) seed_hex: bool,
    pub(super) hotkey_toggle_window: bool,
    pub(super) hotkey_toggle_system_proxy: bool,
    pub(super) hotkey_toggle_tun: bool,
    pub(super) hotkey_cycle_proxy_mode: bool,
    pub(super) hotkey_restart_kernel: bool,
}

pub(super) struct GeneralInputs {
    pub(super) custom_seed_hex: Entity<TextFieldState>,
    pub(super) hotkey_toggle_window: Entity<TextFieldState>,
    pub(super) hotkey_toggle_system_proxy: Entity<TextFieldState>,
    pub(super) hotkey_toggle_tun: Entity<TextFieldState>,
    pub(super) hotkey_cycle_proxy_mode: Entity<TextFieldState>,
    pub(super) hotkey_restart_kernel: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the General & Appearance settings category.
#[derive(Default)]
pub(super) struct GeneralSectionState {
    inputs: Option<GeneralInputs>,
    pub(super) dirty: GeneralDirty,
    pub(super) seed_hex_error: Option<String>,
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
        let seed_hex = format_hex_seed_color(active_seed);

        if self.inputs.is_none() {
            let custom_seed_hex = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(seed_hex)
                    .placeholder(
                        rust_i18n::t!("settings.accent.custom_hex_placeholder").into_owned(),
                    )
            });
            let shortcut_placeholder =
                rust_i18n::t!("settings.hotkeys.shortcut_placeholder").into_owned();
            let hotkey_toggle_window = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.hotkeys.toggle_window.clone().unwrap_or_default())
                    .placeholder(shortcut_placeholder.clone())
            });
            let hotkey_toggle_system_proxy = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(
                        syncable
                            .hotkeys
                            .toggle_system_proxy
                            .clone()
                            .unwrap_or_default(),
                    )
                    .placeholder(shortcut_placeholder.clone())
            });
            let hotkey_toggle_tun = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.hotkeys.toggle_tun.clone().unwrap_or_default())
                    .placeholder(shortcut_placeholder.clone())
            });
            let hotkey_cycle_proxy_mode = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(
                        syncable
                            .hotkeys
                            .cycle_proxy_mode
                            .clone()
                            .unwrap_or_default(),
                    )
                    .placeholder(shortcut_placeholder.clone())
            });
            let hotkey_restart_kernel = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.hotkeys.restart_kernel.clone().unwrap_or_default())
                    .placeholder(shortcut_placeholder)
            });

            let subs = vec![
                cx.subscribe(&custom_seed_hex, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.general.dirty.seed_hex = true;
                        this.general.seed_hex_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&hotkey_toggle_window, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.general.dirty.hotkey_toggle_window = true;
                        this.general.hotkeys_form_error = None;
                        this.general
                            .hotkey_action_errors
                            .remove(&HotkeyAction::ToggleWindow);
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &hotkey_toggle_system_proxy,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.general.dirty.hotkey_toggle_system_proxy = true;
                            this.general.hotkeys_form_error = None;
                            this.general
                                .hotkey_action_errors
                                .remove(&HotkeyAction::ToggleSystemProxy);
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&hotkey_toggle_tun, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.general.dirty.hotkey_toggle_tun = true;
                        this.general.hotkeys_form_error = None;
                        this.general
                            .hotkey_action_errors
                            .remove(&HotkeyAction::ToggleTun);
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &hotkey_cycle_proxy_mode,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.general.dirty.hotkey_cycle_proxy_mode = true;
                            this.general.hotkeys_form_error = None;
                            this.general
                                .hotkey_action_errors
                                .remove(&HotkeyAction::CycleProxyMode);
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(
                    &hotkey_restart_kernel,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.general.dirty.hotkey_restart_kernel = true;
                            this.general.hotkeys_form_error = None;
                            this.general
                                .hotkey_action_errors
                                .remove(&HotkeyAction::RestartKernel);
                            cx.notify();
                        }
                    },
                ),
            ];

            self.synced_revision = settings.revision;
            return self.inputs.insert(GeneralInputs {
                custom_seed_hex,
                hotkey_toggle_window,
                hotkey_toggle_system_proxy,
                hotkey_toggle_tun,
                hotkey_cycle_proxy_mode,
                hotkey_restart_kernel,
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
            sync_single_input(
                &inputs.hotkey_toggle_window,
                self.dirty.hotkey_toggle_window,
                syncable.hotkeys.toggle_window.as_deref().unwrap_or(""),
                window,
                cx,
            );
            sync_single_input(
                &inputs.hotkey_toggle_system_proxy,
                self.dirty.hotkey_toggle_system_proxy,
                syncable
                    .hotkeys
                    .toggle_system_proxy
                    .as_deref()
                    .unwrap_or(""),
                window,
                cx,
            );
            sync_single_input(
                &inputs.hotkey_toggle_tun,
                self.dirty.hotkey_toggle_tun,
                syncable.hotkeys.toggle_tun.as_deref().unwrap_or(""),
                window,
                cx,
            );
            sync_single_input(
                &inputs.hotkey_cycle_proxy_mode,
                self.dirty.hotkey_cycle_proxy_mode,
                syncable.hotkeys.cycle_proxy_mode.as_deref().unwrap_or(""),
                window,
                cx,
            );
            sync_single_input(
                &inputs.hotkey_restart_kernel,
                self.dirty.hotkey_restart_kernel,
                syncable.hotkeys.restart_kernel.as_deref().unwrap_or(""),
                window,
                cx,
            );
            self.synced_revision = settings.revision;
        }
        inputs
    }
}

/// Returns the localized display label for a curated [`ThemeSeedPreset`].
pub(super) fn preset_localized_label(preset: &ThemeSeedPreset) -> String {
    match preset.id {
        "deep_teal" => rust_i18n::t!("settings.accent.presets.deep_teal").into_owned(),
        "ocean_blue" => rust_i18n::t!("settings.accent.presets.ocean_blue").into_owned(),
        "indigo" => rust_i18n::t!("settings.accent.presets.indigo").into_owned(),
        "forest_green" => rust_i18n::t!("settings.accent.presets.forest_green").into_owned(),
        "terracotta" => rust_i18n::t!("settings.accent.presets.terracotta").into_owned(),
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

    /// Programmatically sets the 5 hotkey text fields (for tests or presets).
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
        let (f_win, f_sys, f_tun, f_mode, f_rst) = {
            let inputs = self.general.ensure_inputs(&settings, window, cx);
            (
                inputs.hotkey_toggle_window.clone(),
                inputs.hotkey_toggle_system_proxy.clone(),
                inputs.hotkey_toggle_tun.clone(),
                inputs.hotkey_cycle_proxy_mode.clone(),
                inputs.hotkey_restart_kernel.clone(),
            )
        };
        f_win.update(cx, |s, cx| {
            s.set_value(toggle_window.to_owned(), window, cx)
        });
        f_sys.update(cx, |s, cx| {
            s.set_value(toggle_system_proxy.to_owned(), window, cx)
        });
        f_tun.update(cx, |s, cx| s.set_value(toggle_tun.to_owned(), window, cx));
        f_mode.update(cx, |s, cx| {
            s.set_value(cycle_proxy_mode.to_owned(), window, cx)
        });
        f_rst.update(cx, |s, cx| {
            s.set_value(restart_kernel.to_owned(), window, cx)
        });
        self.general.dirty.hotkey_toggle_window = true;
        self.general.dirty.hotkey_toggle_system_proxy = true;
        self.general.dirty.hotkey_toggle_tun = true;
        self.general.dirty.hotkey_cycle_proxy_mode = true;
        self.general.dirty.hotkey_restart_kernel = true;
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
        let (f_win, f_sys, f_tun, f_mode, f_rst) = {
            let inputs = self.general.ensure_inputs(&settings, window, cx);
            (
                inputs.hotkey_toggle_window.clone(),
                inputs.hotkey_toggle_system_proxy.clone(),
                inputs.hotkey_toggle_tun.clone(),
                inputs.hotkey_cycle_proxy_mode.clone(),
                inputs.hotkey_restart_kernel.clone(),
            )
        };

        let mut cfg = HotkeysConfig {
            enabled,
            toggle_window: normalize_optional_text(f_win.read(cx).value().as_ref()),
            toggle_system_proxy: normalize_optional_text(f_sys.read(cx).value().as_ref()),
            toggle_tun: normalize_optional_text(f_tun.read(cx).value().as_ref()),
            cycle_proxy_mode: normalize_optional_text(f_mode.read(cx).value().as_ref()),
            restart_kernel: normalize_optional_text(f_rst.read(cx).value().as_ref()),
        };

        if let Err(err) = cfg.normalize_and_validate() {
            self.general.hotkeys_form_error = Some(err.to_string());
            cx.notify();
            return false;
        }

        self.general.hotkeys_form_error = None;
        self.general.hotkey_action_errors.clear();
        self.general.hotkeys_saving = true;
        self.general.dirty.hotkey_toggle_window = false;
        self.general.dirty.hotkey_toggle_system_proxy = false;
        self.general.dirty.hotkey_toggle_tun = false;
        self.general.dirty.hotkey_cycle_proxy_mode = false;
        self.general.dirty.hotkey_restart_kernel = false;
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
        let fields = {
            let inputs = self.general.ensure_inputs(&settings, window, cx);
            [
                inputs.hotkey_toggle_window.clone(),
                inputs.hotkey_toggle_system_proxy.clone(),
                inputs.hotkey_toggle_tun.clone(),
                inputs.hotkey_cycle_proxy_mode.clone(),
                inputs.hotkey_restart_kernel.clone(),
            ]
        };
        for field in fields {
            field.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.general.dirty.hotkey_toggle_window = false;
        self.general.dirty.hotkey_toggle_system_proxy = false;
        self.general.dirty.hotkey_toggle_tun = false;
        self.general.dirty.hotkey_cycle_proxy_mode = false;
        self.general.dirty.hotkey_restart_kernel = false;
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
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(self.render_appearance_card(&settings, cx))
            .child(self.render_language_startup_card(&settings, cx))
            .child(self.render_hotkeys_card(&settings, cx))
    }

    fn render_appearance_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let Some(inputs) = self.general.inputs.as_ref() else {
            return SectionCard::new();
        };

        let current_mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let active_seed = syncable.theme_seed_color.unwrap_or(DEFAULT_SEED_ARGB);

        let mode_view = cx.weak_entity();
        let appearance_selector = segmented_group(
            ButtonGroup::connected(
                "settings-theme-mode",
                rust_i18n::t!("settings.appearance.title").into_owned(),
                [
                    ButtonGroupItem::new(
                        "light",
                        rust_i18n::t!("settings.theme.light").into_owned(),
                    ),
                    ButtonGroupItem::new("dark", rust_i18n::t!("settings.theme.dark").into_owned()),
                    ButtonGroupItem::new(
                        "system",
                        rust_i18n::t!("settings.theme.system").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::Small)
            .selection(
                ButtonGroupSelection::SingleRequired,
                [current_mode.as_config_str().into()],
            )
            .on_change(move |selected, _, cx| {
                if let Some(first) = selected.first()
                    && let Some(mode) = AppearanceMode::from_config_str(first.as_ref())
                {
                    let _ = mode_view.update(cx, |this, cx| {
                        this.apply_theme_mode(mode, cx);
                    });
                }
            }),
        );

        let active_preset_id = SEED_COLOR_PRESETS
            .iter()
            .find(|preset| preset.argb == active_seed)
            .map(|preset| preset.id);

        let swatch_items: Vec<ChipGroupItem> = SEED_COLOR_PRESETS
            .iter()
            .map(|preset| {
                let is_selected = preset.argb == active_seed;
                let swatch_color = argb_to_hsla(Argb::from_u32(preset.argb));
                let swatch_dot = div()
                    .size(px(16.0))
                    .rounded_full()
                    .bg(swatch_color)
                    .border_1()
                    .border_color(if is_selected {
                        tokens.on_secondary_container.opacity(0.25)
                    } else {
                        tokens.outline_variant
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(is_selected, |el| {
                        el.child(
                            symbol_icon(Symbol::CHECK)
                                .size(px(11.0))
                                .color_override(gpui::white()),
                        )
                    });

                ChipGroupItem::new(preset.id, preset_localized_label(preset))
                    .leading_icon(swatch_dot)
            })
            .collect();

        let swatch_view = cx.weak_entity();
        let swatch_row = ChipGroup::new(
            "settings-seed-swatches",
            rust_i18n::t!("settings.accent.label").into_owned(),
            swatch_items,
        )
        .selection(
            ChipGroupSelection::SingleRequired,
            active_preset_id.into_iter().map(SharedString::from),
        )
        .on_change(move |selected, window, cx| {
            if let Some(first) = selected.first()
                && let Some(preset) = SEED_COLOR_PRESETS
                    .iter()
                    .find(|preset| preset.id == first.as_ref())
            {
                let preset_argb = preset.argb;
                let _ = swatch_view.update(cx, |this, cx| {
                    this.apply_seed_color(Some(preset_argb), window, cx);
                });
            }
        });

        let mut hex_field = TextField::outlined(
            "settings-custom-seed-hex",
            rust_i18n::t!("settings.accent.custom_hex_label").into_owned(),
            &inputs.custom_seed_hex,
        );
        if let Some(err) = self.general.seed_hex_error.as_ref() {
            hex_field = hex_field.error(err.clone());
        }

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
        let reset_seed_btn = Button::outlined(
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

        SectionCard::new()
            .title(rust_i18n::t!("settings.appearance.title").into_owned())
            .header_trailing(appearance_selector)
            .child(swatch_row)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(10.0))
                    .child(div().w(px(220.0)).max_w_full().child(hex_field))
                    .child(
                        div()
                            .pt(px(8.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(apply_hex_btn)
                            .child(reset_seed_btn),
                    ),
            )
    }

    fn render_language_startup_card(
        &self,
        settings: &SettingsSlice,
        _cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let syncable = &settings.syncable;
        let local = &settings.local;

        let current_locale =
            crate::i18n::AppLocale::from_config_str(&syncable.locale).unwrap_or_default();
        let locale_commands = self.commands.clone();
        let locale_selector = segmented_group(
            ButtonGroup::connected(
                "settings-locale",
                rust_i18n::t!("settings.general.title").into_owned(),
                [
                    ButtonGroupItem::new(
                        "zh-CN",
                        rust_i18n::t!("settings.locale.zh_cn").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "en-US",
                        rust_i18n::t!("settings.locale.en_us").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::Small)
            .selection(
                ButtonGroupSelection::SingleRequired,
                [current_locale.as_config_str().into()],
            )
            .on_change(move |selected, _, cx| {
                if let Some(first) = selected.first()
                    && let Some(locale) = crate::i18n::AppLocale::from_config_str(first.as_ref())
                {
                    let tag = locale.as_config_str();
                    crate::i18n::apply_locale(tag);
                    crate::i18n::sync_editor_labels(cx);
                    locale_commands.set_locale(tag);
                    cx.refresh_windows();
                }
            }),
        );

        let autolaunch_commands = self.commands.clone();
        let auto_launch_row = SwitchRow::new(
            "settings-auto-launch",
            rust_i18n::t!("settings.machine.auto_launch").into_owned(),
            local.auto_launch,
        )
        .on_change(move |enabled, _, _| {
            autolaunch_commands.set_auto_launch(enabled);
        });

        let silent_commands = self.commands.clone();
        let silent_start_row = SwitchRow::new(
            "settings-silent-start",
            rust_i18n::t!("settings.machine.silent_start").into_owned(),
            local.silent_start,
        )
        .on_change(move |enabled, _, _| {
            silent_commands.set_silent_start(enabled);
        });

        let confirm_exit_commands = self.commands.clone();
        let confirm_on_exit_row = SwitchRow::new(
            "settings-confirm-on-exit",
            rust_i18n::t!("settings.machine.confirm_on_exit").into_owned(),
            syncable.confirm_on_exit,
        )
        .on_change(move |enabled, _, _| {
            confirm_exit_commands.set_confirm_on_exit(enabled);
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.general.title").into_owned())
            .header_trailing(locale_selector)
            .child(
                SwitchGroup::new()
                    .row(auto_launch_row)
                    .row(silent_start_row)
                    .row(confirm_on_exit_row),
            )
    }

    fn render_hotkeys_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hotkeys = &settings.syncable.hotkeys;
        let Some(inputs) = self.general.inputs.as_ref() else {
            return SectionCard::new();
        };

        let toggle_view = cx.weak_entity();
        let enable_row = SwitchRow::new(
            "settings-hotkeys-enabled",
            rust_i18n::t!("settings.hotkeys.enabled").into_owned(),
            hotkeys.enabled,
        )
        .on_change(move |enabled, window, cx| {
            let _ = toggle_view.update(cx, |this, cx| {
                this.apply_hotkeys_with_enabled(enabled, window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.hotkeys.title").into_owned())
            .child(SwitchGroup::new().row(enable_row));

        // Progressive disclosure: collapse all 5 hotkey inputs when hotkeys are disabled.
        if !hotkeys.enabled {
            return card;
        }

        let build_hotkey_field = |id: &'static str,
                                  label_key: &'static str,
                                  state: &Entity<TextFieldState>,
                                  action: HotkeyAction| {
            let mut field = TextField::outlined(id, rust_i18n::t!(label_key).into_owned(), state);
            if let Some(err) = self.hotkey_action_error(action) {
                field = field.error(err.to_owned());
            }
            field
        };

        let f_toggle_window = build_hotkey_field(
            "settings-hotkey-toggle-window",
            "settings.hotkeys.toggle_window",
            &inputs.hotkey_toggle_window,
            HotkeyAction::ToggleWindow,
        );
        let f_toggle_sysproxy = build_hotkey_field(
            "settings-hotkey-toggle-system-proxy",
            "settings.hotkeys.toggle_system_proxy",
            &inputs.hotkey_toggle_system_proxy,
            HotkeyAction::ToggleSystemProxy,
        );
        let f_toggle_tun = build_hotkey_field(
            "settings-hotkey-toggle-tun",
            "settings.hotkeys.toggle_tun",
            &inputs.hotkey_toggle_tun,
            HotkeyAction::ToggleTun,
        );
        let f_cycle_mode = build_hotkey_field(
            "settings-hotkey-cycle-proxy-mode",
            "settings.hotkeys.cycle_proxy_mode",
            &inputs.hotkey_cycle_proxy_mode,
            HotkeyAction::CycleProxyMode,
        );
        let f_restart_kernel = build_hotkey_field(
            "settings-hotkey-restart-kernel",
            "settings.hotkeys.restart_kernel",
            &inputs.hotkey_restart_kernel,
            HotkeyAction::RestartKernel,
        );

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-hotkeys-apply",
            rust_i18n::t!("settings.hotkeys.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(self.general.hotkeys_saving)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_hotkeys_form(window, cx);
            });
        });

        let clear_view = cx.weak_entity();
        let clear_btn = Button::outlined(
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

        card = card
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(f_toggle_window))
                    .child(div().flex_1().min_w(px(220.0)).child(f_toggle_sysproxy)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(f_toggle_tun))
                    .child(div().flex_1().min_w(px(220.0)).child(f_cycle_mode)),
            )
            .child(div().w(px(300.0)).max_w_full().child(f_restart_kernel));

        if let Some(err) = self.general.hotkeys_form_error.as_ref() {
            card = card.child(
                Banner::new("settings-hotkeys-error", err.clone())
                    .tone(SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(apply_btn)
                .child(clear_btn),
        )
    }
}
