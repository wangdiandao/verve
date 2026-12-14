//! Localized UI labels for [`crate::CodeEditor`] search bar and diagnostic popovers.

use gpui::{App, Global, SharedString};

/// Localized strings rendered by `verve-editor`'s Find & Replace bar and diagnostic popovers.
///
/// Applications call [`set_editor_labels`] on startup and whenever the active locale changes.
/// When unset, defaults to concise English labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorLabels {
    /// Placeholder / accessible label for the Find input (`"Find"`).
    pub find: SharedString,
    /// Placeholder / accessible label for the Replace input (`"Replace"`).
    pub replace: SharedString,
    /// Accessible label for the Match Case toggle (`"Match case"`).
    pub match_case: SharedString,
    /// Accessible label for the Previous Match button (`"Previous match"`).
    pub previous_match: SharedString,
    /// Accessible label for the Next Match button (`"Next match"`).
    pub next_match: SharedString,
    /// Accessible label for the Toggle Replace button (`"Toggle replace"`).
    pub toggle_replace: SharedString,
    /// Accessible label for the Close Search button (`"Close search"`).
    pub close_search: SharedString,
    /// Button label for replacing the current match (`"Replace"`).
    pub replace_one: SharedString,
    /// Button label for replacing all matches (`"Replace All"`).
    pub replace_all: SharedString,
    /// Diagnostic severity badge for errors (`"Error"`).
    pub severity_error: SharedString,
    /// Diagnostic severity badge for warnings (`"Warning"`).
    pub severity_warning: SharedString,
    /// Diagnostic severity badge for info diagnostics (`"Info"`).
    pub severity_info: SharedString,
    /// Diagnostic severity badge for hints (`"Hint"`).
    pub severity_hint: SharedString,
    /// When `true`, static Mihomo YAML/JS completion descriptions are rendered in Simplified Chinese.
    pub prefer_zh_completions: bool,
}

impl Default for EditorLabels {
    fn default() -> Self {
        Self {
            find: SharedString::new_static("Find"),
            replace: SharedString::new_static("Replace"),
            match_case: SharedString::new_static("Match case"),
            previous_match: SharedString::new_static("Previous match"),
            next_match: SharedString::new_static("Next match"),
            toggle_replace: SharedString::new_static("Toggle replace"),
            close_search: SharedString::new_static("Close search"),
            replace_one: SharedString::new_static("Replace"),
            replace_all: SharedString::new_static("Replace All"),
            severity_error: SharedString::new_static("Error"),
            severity_warning: SharedString::new_static("Warning"),
            severity_info: SharedString::new_static("Info"),
            severity_hint: SharedString::new_static("Hint"),
            prefer_zh_completions: false,
        }
    }
}

impl Global for EditorLabels {}

/// Installs localized [`EditorLabels`] for all [`crate::CodeEditor`] overlays in `cx`.
pub fn set_editor_labels(labels: EditorLabels, cx: &mut App) {
    cx.set_global(labels);
}

/// Returns the active [`EditorLabels`], falling back to [`EditorLabels::default`] when unset.
pub(crate) fn editor_labels(cx: &App) -> EditorLabels {
    cx.try_global::<EditorLabels>().cloned().unwrap_or_default()
}
