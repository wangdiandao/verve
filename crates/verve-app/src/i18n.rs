//! Application localization helpers backed by `rust-i18n` (`zh-CN` / `en-US`).

mod errors;

use gpui::App;
use gpui_material::{MaterialStrings, set_material_strings};
use verve_editor::{EditorLabels, set_editor_labels};

pub use errors::{
    localize_config_error, localize_core_error, localize_kernel_error,
    localize_runtime_error_message, localize_sync_error, localize_sys_error,
    localize_tun_unavailable,
};

/// Supported desktop UI locales for Verve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AppLocale {
    /// Simplified Chinese (`zh-CN`).
    #[default]
    ZhCn,
    /// American English (`en-US`).
    EnUs,
}

impl AppLocale {
    /// Parses a persisted configuration locale string (case-insensitive).
    pub fn from_config_str(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.as_str() {
            "zh" | "zh-cn" => Some(Self::ZhCn),
            "en" | "en-us" => Some(Self::EnUs),
            _ => None,
        }
    }

    /// Returns the canonical BCP 47 tag persisted in `settings.toml`.
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }
}

/// Applies `raw` (defaulting to `zh-CN` when unrecognized) to `rust_i18n` globally.
pub fn apply_locale(raw: &str) -> AppLocale {
    let locale = AppLocale::from_config_str(raw).unwrap_or_default();
    rust_i18n::set_locale(locale.as_config_str());
    locale
}

/// Returns the currently active [`AppLocale`] from `rust_i18n::locale()`.
pub fn current_locale() -> AppLocale {
    AppLocale::from_config_str(&rust_i18n::locale()).unwrap_or_default()
}

/// Synchronizes `verve-editor`'s Find/Replace and diagnostic severity labels with the active locale.
pub fn sync_editor_labels(cx: &mut App) {
    set_editor_labels(
        EditorLabels {
            find: rust_i18n::t!("editor.find").into_owned().into(),
            replace: rust_i18n::t!("editor.replace").into_owned().into(),
            match_case: rust_i18n::t!("editor.match_case").into_owned().into(),
            previous_match: rust_i18n::t!("editor.previous_match").into_owned().into(),
            next_match: rust_i18n::t!("editor.next_match").into_owned().into(),
            toggle_replace: rust_i18n::t!("editor.toggle_replace").into_owned().into(),
            close_search: rust_i18n::t!("editor.close_search").into_owned().into(),
            replace_one: rust_i18n::t!("editor.replace_one").into_owned().into(),
            replace_all: rust_i18n::t!("editor.replace_all").into_owned().into(),
            severity_error: rust_i18n::t!("editor.severity_error").into_owned().into(),
            severity_warning: rust_i18n::t!("editor.severity_warning").into_owned().into(),
            severity_info: rust_i18n::t!("editor.severity_info").into_owned().into(),
            severity_hint: rust_i18n::t!("editor.severity_hint").into_owned().into(),
        },
        cx,
    );
}

/// Synchronizes `gpui-material`'s built-in [`MaterialStrings`] (color picker, text/number inputs,
/// command palette, menus, overlays, and window chrome defaults) with the active locale.
pub fn sync_material_strings(cx: &mut App) {
    let strings = MaterialStrings::default()
        .dismiss(rust_i18n::t!("material.dismiss").into_owned())
        .dismiss_message(rust_i18n::t!("material.dismiss_message").into_owned())
        .dismiss_overlay(rust_i18n::t!("material.dismiss_overlay").into_owned())
        .close(rust_i18n::t!("material.close").into_owned())
        .close_actions(rust_i18n::t!("material.close_actions").into_owned())
        .close_search(rust_i18n::t!("material.close_search").into_owned())
        .cancel(rust_i18n::t!("material.cancel").into_owned())
        .confirm(rust_i18n::t!("material.confirm").into_owned())
        .clear(rust_i18n::t!("material.clear").into_owned())
        .show_password(rust_i18n::t!("material.show_password").into_owned())
        .hide_password(rust_i18n::t!("material.hide_password").into_owned())
        .open_options(rust_i18n::t!("material.open_options").into_owned())
        .close_options(rust_i18n::t!("material.close_options").into_owned())
        .no_matching_options(rust_i18n::t!("material.no_matching_options").into_owned())
        .more_actions(rust_i18n::t!("material.more_actions").into_owned())
        .expand(rust_i18n::t!("material.expand").into_owned())
        .collapse(rust_i18n::t!("material.collapse").into_owned())
        .searching(rust_i18n::t!("material.searching").into_owned())
        .no_results(rust_i18n::t!("material.no_results").into_owned())
        .search_prompt(rust_i18n::t!("material.search_prompt").into_owned())
        .minimize(rust_i18n::t!("shell.window.minimize").into_owned())
        .maximize(rust_i18n::t!("shell.window.maximize").into_owned())
        .restore(rust_i18n::t!("shell.window.restore").into_owned())
        .options(rust_i18n::t!("material.options").into_owned())
        .decrease(rust_i18n::t!("material.decrease").into_owned())
        .increase(rust_i18n::t!("material.increase").into_owned())
        .no_color(rust_i18n::t!("material.no_color").into_owned())
        .select_color(rust_i18n::t!("material.select_color").into_owned())
        .color_presets(rust_i18n::t!("material.color_presets").into_owned())
        .hue(rust_i18n::t!("material.hue").into_owned())
        .saturation(rust_i18n::t!("material.saturation").into_owned())
        .lightness(rust_i18n::t!("material.lightness").into_owned())
        .alpha(rust_i18n::t!("material.alpha").into_owned())
        .hex(rust_i18n::t!("material.hex").into_owned())
        .command_palette(rust_i18n::t!("command_palette.accessible_label").into_owned())
        .sort_ascending(rust_i18n::t!("material.sort_ascending").into_owned())
        .sort_descending(rust_i18n::t!("material.sort_descending").into_owned());
    set_material_strings(strings, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

    #[gpui::test]
    fn sync_material_strings_tracks_zh_cn_and_en_us_locales(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let theme = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(theme, cx);

            apply_locale("zh-CN");
            sync_material_strings(cx);
            let zh = gpui_material::material_strings(cx);
            assert_eq!(zh.clear.as_ref(), "清除");
            assert_eq!(zh.hue.as_ref(), "色相");
            assert_eq!(zh.command_palette.as_ref(), "命令面板");

            apply_locale("en-US");
            sync_material_strings(cx);
            let en = gpui_material::material_strings(cx);
            assert_eq!(en.clear.as_ref(), "Clear");
            assert_eq!(en.hue.as_ref(), "Hue");
            assert_eq!(en.command_palette.as_ref(), "Command Palette");

            apply_locale("zh-CN");
            sync_material_strings(cx);
        });
    }
}
