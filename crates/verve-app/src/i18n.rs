//! Application localization helpers backed by `rust-i18n` (`zh-CN` / `en-US`).

mod errors;

use gpui::App;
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
