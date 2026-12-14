//! Native Material Design 3 YAML and JavaScript code editor for Verve.
//!
//! Built directly on `gpui-base` and `gpui-material` (without `gpui-component`),
//! providing Tree-sitter incremental syntax highlighting, structural code folding,
//! Material 3 harmonized syntax colors, static Mihomo YAML and JavaScript override
//! completions, Find & Replace, and inline diagnostics with jump-to-line navigation.

#![warn(missing_docs)]

pub mod completion;
pub mod diagnostics;
pub mod editor;
mod fast_yaml;
pub mod gutter;
pub mod highlighter;
pub mod labels;
pub mod language;
mod overlay;
mod popovers;
mod search;
mod syntax_context;
pub mod theme;

pub use completion::MihomoCompletionProvider;
pub use diagnostics::{
    EditorDiagnostic, EditorDiagnosticSeverity, apply_diagnostics, clear_diagnostics, jump_to_line,
};
pub use editor::{
    A11Y_VALUE_EXPOSE_MAX_BYTES, CodeEditor, EditorStateExt, create_editor_state,
    editor_equals_str, editor_is_dirty, editor_is_large_document, set_soft_wrap,
};
pub use gpui_base::input::{EditorState, InputEvent};
pub use gutter::GutterStyle;
pub use highlighter::{
    LARGE_DOCUMENT_MAX_BYTES, LARGE_DOCUMENT_MAX_LINES, TreeSitterSyntaxHighlighter,
    is_large_document, is_large_rope,
};
pub use labels::{EditorLabels, set_editor_labels};
pub use language::{EditorLanguage, init};
pub use theme::MaterialHighlightTheme;
