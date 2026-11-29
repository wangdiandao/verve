//! Diagnostics projection and jump-to-line helpers for [`EditorState`].

use gpui::{App, Entity, Window};
use gpui_base::input::{Diagnostic, DiagnosticSeverity, EditorState, Position, Rope, RopeExt as _};
#[cfg(test)]
use gpui_base::input::{DiagnosticEntry, DiagnosticSet};

/// Diagnostic severity level displayed as squiggly underlines and diagnostic popovers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditorDiagnosticSeverity {
    /// Fatal syntax, schema, or compilation error.
    Error,
    /// Non-fatal warning.
    Warning,
    /// Informational message.
    Info,
    /// Subtle suggestion or hint.
    Hint,
}

impl From<EditorDiagnosticSeverity> for DiagnosticSeverity {
    fn from(severity: EditorDiagnosticSeverity) -> Self {
        match severity {
            EditorDiagnosticSeverity::Error => Self::Error,
            EditorDiagnosticSeverity::Warning => Self::Warning,
            EditorDiagnosticSeverity::Info => Self::Info,
            EditorDiagnosticSeverity::Hint => Self::Hint,
        }
    }
}

/// Compiler or validator diagnostic positioned in 1-based `(line, column)` coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorDiagnostic {
    /// 1-based line number in the document (`1` is the first line).
    pub line: usize,
    /// Optional 1-based character column within `line`. When omitted, the entire line is underlined.
    pub column: Option<usize>,
    /// Visual and semantic severity level.
    pub severity: EditorDiagnosticSeverity,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Optional diagnostic source label (for example `"yaml"` or `"verve-compiler"`).
    pub source: Option<String>,
}

/// Converts a 1-based [`EditorDiagnostic`] into a `gpui-base` [`Diagnostic`] clamped to `text`.
pub(crate) fn to_base_diagnostic(text: &Rope, diag: &EditorDiagnostic) -> Diagnostic {
    let line_count = text.lines_len().max(1);
    let zero_line = diag.line.saturating_sub(1).min(line_count - 1);
    let line_slice = text.slice_line(zero_line);
    let line_chars = line_slice.len_chars();

    let (start_char, end_char) = if line_chars == 0 {
        (0, 0)
    } else if let Some(col_1_based) = diag.column {
        let start = col_1_based.saturating_sub(1).min(line_chars - 1);
        let end = (start + 1).min(line_chars);
        (start, end)
    } else {
        let leading_ws = line_slice
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .count();
        let start = if leading_ws < line_chars {
            leading_ws
        } else {
            0
        };
        (start, line_chars)
    };

    let start = Position::new(zero_line as u32, start_char as u32);
    let end = Position::new(zero_line as u32, end_char as u32);

    let mut base = Diagnostic::new(start..end, diag.message.clone()).with_severity(diag.severity);
    if let Some(source) = &diag.source {
        base = base.with_source(source.clone());
    }
    base
}

/// Builds a [`DiagnosticSet`] from a slice of [`EditorDiagnostic`] values against `text`.
#[cfg(test)]
pub(crate) fn build_diagnostic_set(text: &Rope, diagnostics: &[EditorDiagnostic]) -> DiagnosticSet {
    let mut set = DiagnosticSet::new(text);
    for diag in diagnostics {
        set.push(to_base_diagnostic(text, diag));
    }
    set
}

/// Converts a single [`EditorDiagnostic`] into a resolved byte-range [`DiagnosticEntry`].
#[cfg(test)]
pub(crate) fn to_diagnostic_entry(text: &Rope, diag: &EditorDiagnostic) -> DiagnosticEntry {
    let base = to_base_diagnostic(text, diag);
    let start = text.position_to_offset(&base.range.start);
    let end = text.position_to_offset(&base.range.end);
    DiagnosticEntry {
        range: start..end,
        diagnostic: base,
    }
}

/// Replaces all diagnostics on `state` with `diagnostics`.
pub fn apply_diagnostics(
    state: &Entity<EditorState>,
    diagnostics: &[EditorDiagnostic],
    cx: &mut App,
) {
    state.update(cx, |editor, cx| {
        let text = editor.text().clone();
        let converted: Vec<Diagnostic> = diagnostics
            .iter()
            .map(|diag| to_base_diagnostic(&text, diag))
            .collect();
        if let Some(set) = editor.diagnostics_mut() {
            set.reset(&text);
            set.extend(converted);
        }
        editor.clear_diagnostic_popover(cx);
        cx.notify();
    });
}

/// Clears all diagnostics and dismisses any active diagnostic popover on `state`.
pub fn clear_diagnostics(state: &Entity<EditorState>, cx: &mut App) {
    state.update(cx, |editor, cx| {
        if let Some(set) = editor.diagnostics_mut() {
            set.clear();
        }
        editor.clear_diagnostic_popover(cx);
        cx.notify();
    });
}

/// Moves the caret to a 1-based `(line, optional column)` location, scrolls it into view, and focuses the editor.
pub fn jump_to_line(
    state: &Entity<EditorState>,
    line_1_based: usize,
    column_1_based: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |editor, cx| {
        let text = editor.text();
        let line_count = text.lines_len().max(1);
        let zero_line = line_1_based.saturating_sub(1).min(line_count - 1);
        let line_chars = text.slice_line(zero_line).len_chars();
        let zero_col = column_1_based
            .unwrap_or(1)
            .saturating_sub(1)
            .min(line_chars);
        let pos = Position::new(zero_line as u32, zero_col as u32);
        editor.set_cursor_position(pos, window, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_diagnostics_handling_empty_out_of_range_and_utf8() {
        // Empty buffer
        let empty = Rope::from_str("");
        let entry = to_diagnostic_entry(
            &empty,
            &EditorDiagnostic {
                line: 5,
                column: Some(10),
                severity: EditorDiagnosticSeverity::Error,
                message: "empty file".into(),
                source: Some("yaml".into()),
            },
        );
        assert_eq!(entry.range, 0..0);
        assert_eq!(entry.severity, DiagnosticSeverity::Error);
        assert_eq!(entry.source.as_deref(), Some("yaml"));

        // Multibyte UTF-8 line with explicit 1-based column
        let utf8 = Rope::from_str("name: 节点一\nport: abc\n");
        let entry_utf8 = to_diagnostic_entry(
            &utf8,
            &EditorDiagnostic {
                line: 1,
                column: Some(7), // '节' (0-based char 6, byte 6..9)
                severity: EditorDiagnosticSeverity::Warning,
                message: "non-ASCII name".into(),
                source: None,
            },
        );
        assert_eq!(entry_utf8.range, 6..9);
        assert_eq!(utf8.slice(entry_utf8.range.clone()).to_string(), "节");

        // Out-of-range line clamps to last line; None column underlines trimmed line
        let set = build_diagnostic_set(
            &utf8,
            &[EditorDiagnostic {
                line: 99,
                column: None,
                severity: EditorDiagnosticSeverity::Info,
                message: "eof hint".into(),
                source: None,
            }],
        );
        assert_eq!(set.len(), 1);

        // Full-line underline skips leading indentation
        let indented = Rope::from_str("dns:\n  enable: maybe");
        let indented_entry = to_diagnostic_entry(
            &indented,
            &EditorDiagnostic {
                line: 2,
                column: None,
                severity: EditorDiagnosticSeverity::Error,
                message: "expected boolean".into(),
                source: Some("verve-compiler".into()),
            },
        );
        assert_eq!(
            indented.slice(indented_entry.range.clone()).to_string(),
            "enable: maybe"
        );
    }
}
