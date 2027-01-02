use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_content_item, setting_control_item,
};
use crate::shell::is_dark_window_appearance;
use crate::shell::nav::{symbol_icon, symbol_icon_state};
use gpui::{App, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::theme::Argb;
use gpui_material::{
    Button, ColorPicker, ColorPickerColors, ColorPickerPreset, ControlSize, ListSection,
};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, ModeButtonGroup, ModeOption, SEED_COLOR_PRESETS,
    ThemeSeedPreset, UiDensity, apply_theme, build_material_theme_with_options, theme_tokens,
};

/// Returns the localized display label for a curated [`ThemeSeedPreset`].
fn preset_localized_label(preset: &ThemeSeedPreset) -> String {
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
    /// Commits a dynamic seed color directly through the retained [`gpui_material::ColorPickerState`]
    /// (emitting [`gpui_material::ColorPickerEvent::Change`] and updating the theme live).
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

    /// Applies an optional ARGB dynamic seed color live, syncs the [`gpui_material::ColorPickerState`], and persists it.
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

    pub(super) fn render_appearance_card(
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
                        .child(self.target(Field::Accent, color_picker)),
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
                self.target(Field::Theme, appearance_selector),
                &tokens,
            ))
            .item(setting_control_item(
                "settings-ui-density-row",
                rust_i18n::t!("settings.appearance.ui_density").into_owned(),
                self.target(Field::Density, density_selector),
                &tokens,
            ))
            .item(setting_control_item(
                "settings-contrast-row",
                rust_i18n::t!("settings.appearance.contrast").into_owned(),
                self.target(Field::Contrast, contrast),
                &tokens,
            ))
            .item(accent_row);

        editorial_list_section(
            rust_i18n::t!("settings.appearance.title").into_owned(),
            Some(self.target(Field::ResetAppearance, reset)),
            section,
        )
        .into_any_element()
    }
}
