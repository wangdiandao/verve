//! Theme, contrast, and locale synchronization for mounted views.

use super::AppShell;
use gpui::{Context, WindowAppearance};
use gpui_material::MaterialTheme;
use verve_core::SettingsSlice;
use verve_ui_kit::{
    AppearanceMode, ContrastLevel, DEFAULT_SEED_ARGB, UiDensity, apply_theme,
    build_material_theme_with_options,
};

/// Returns `true` when `appearance` represents a dark OS window appearance.
pub(crate) const fn is_dark_window_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

pub(crate) fn effective_contrast(settings: &SettingsSlice, system: ContrastLevel) -> ContrastLevel {
    if settings.local.high_contrast {
        ContrastLevel::High
    } else {
        system
    }
}

/// Builds the active [`MaterialTheme`] from `settings`, the host window `appearance`,
/// and the resolved accessibility [`ContrastLevel`].
pub(crate) fn build_theme_from_settings_with_contrast(
    settings: &SettingsSlice,
    appearance: WindowAppearance,
    contrast: ContrastLevel,
) -> MaterialTheme {
    let mode = AppearanceMode::from_config_str(&settings.syncable.theme_mode)
        .unwrap_or(AppearanceMode::System);
    let density = UiDensity::from_config_str(&settings.local.ui_density).unwrap_or_default();
    build_material_theme_with_options(
        mode,
        settings
            .syncable
            .theme_seed_color
            .or(Some(DEFAULT_SEED_ARGB)),
        is_dark_window_appearance(appearance),
        density,
        effective_contrast(settings, contrast),
    )
}

impl AppShell {
    pub(super) fn sync_settings(&self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings().clone();
        let contrast = gpui_material::current_contrast(cx);
        apply_theme(
            build_theme_from_settings_with_contrast(&settings, appearance, contrast),
            cx,
        );
        crate::i18n::apply_locale(&settings.syncable.locale);
        crate::i18n::sync_editor_labels(cx);
        crate::i18n::sync_material_strings(cx);
        self.notify_theme_dependents(cx);
    }

    /// Synchronizes the active [`MaterialTheme`] with a changed OS window `appearance`
    /// when `syncable.theme_mode` is set to `"system"`, and refreshes OS high-contrast state.
    pub fn sync_system_appearance(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        let prev_contrast = gpui_material::current_contrast(cx);
        let contrast = gpui_material::sync_system_contrast(cx);
        let settings = self.store.read(cx).settings().clone();
        let mode = AppearanceMode::from_config_str(&settings.syncable.theme_mode)
            .unwrap_or(AppearanceMode::System);
        if mode != AppearanceMode::System && contrast == prev_contrast {
            return;
        }
        apply_theme(
            build_theme_from_settings_with_contrast(&settings, appearance, contrast),
            cx,
        );
        self.notify_theme_dependents(cx);
    }

    fn notify_theme_dependents(&self, cx: &mut Context<Self>) {
        self.outlet.notify(cx);
        self.sheet_host.update(cx, |_, cx| cx.notify());
        self.confirm_host.update(cx, |_, cx| cx.notify());
        self.modal_host.update(cx, |_, cx| cx.notify());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn build_theme_from_settings(
        settings: &SettingsSlice,
        appearance: WindowAppearance,
    ) -> MaterialTheme {
        build_theme_from_settings_with_contrast(settings, appearance, ContrastLevel::Standard)
    }

    #[test]
    fn build_theme_from_settings_follows_system_and_respects_explicit_modes() {
        let mut settings = SettingsSlice::default();
        settings.syncable.theme_mode = "system".to_owned();
        settings.syncable.theme_seed_color = Some(0xFF9C_413D);
        settings.local.ui_density = "compact".to_owned();

        let light = build_theme_from_settings(&settings, WindowAppearance::Light);
        assert!(!verve_ui_kit::is_dark_theme(&light));
        assert_eq!(
            UiDensity::from_material_density(light.layout.density),
            UiDensity::Compact
        );

        let vibrant_light = build_theme_from_settings(&settings, WindowAppearance::VibrantLight);
        assert!(!verve_ui_kit::is_dark_theme(&vibrant_light));

        let dark = build_theme_from_settings(&settings, WindowAppearance::Dark);
        assert!(verve_ui_kit::is_dark_theme(&dark));
        assert_eq!(
            UiDensity::from_material_density(dark.layout.density),
            UiDensity::Compact
        );

        let vibrant_dark = build_theme_from_settings(&settings, WindowAppearance::VibrantDark);
        assert!(verve_ui_kit::is_dark_theme(&vibrant_dark));

        // Explicit modes ignore OS appearance changes.
        settings.syncable.theme_mode = "light".to_owned();
        assert!(!verve_ui_kit::is_dark_theme(&build_theme_from_settings(
            &settings,
            WindowAppearance::Dark
        )));

        settings.syncable.theme_mode = "dark".to_owned();
        assert!(verve_ui_kit::is_dark_theme(&build_theme_from_settings(
            &settings,
            WindowAppearance::Light
        )));

        let standard = build_theme_from_settings_with_contrast(
            &settings,
            WindowAppearance::Light,
            ContrastLevel::Standard,
        );
        let high = build_theme_from_settings_with_contrast(
            &settings,
            WindowAppearance::Light,
            ContrastLevel::High,
        );
        settings.local.high_contrast = true;
        let local = build_theme_from_settings(&settings, WindowAppearance::Light);
        let primary = gpui_material::theme::ColorRole::Primary;
        assert_eq!(high.colors.color(primary), local.colors.color(primary));
        assert_ne!(
            standard
                .colors
                .color(gpui_material::theme::ColorRole::Primary),
            high.colors.color(gpui_material::theme::ColorRole::Primary),
            "high contrast theme must derive distinct higher-contrast roles"
        );
    }
}
