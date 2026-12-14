//! Material Design 3 [`CodeEditor`] element and [`create_editor_state`] factory.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, DefiniteLength, Edges, ElementId, Entity, InteractiveElement as _,
    IntoElement, Length, ParentElement as _, Refineable as _, RenderOnce, Role, SharedString,
    StyleRefinement, Styled, Window, div, px, relative,
};
use gpui_base::input::{
    DiagnosticColors, Editor as BaseEditor, EditorState, InputAccessibility, InputEditorStyle,
    RopeExt as _,
};
use gpui_base::{InputBase, RoleOverride};
use verve_ui_kit::theme_tokens;

use crate::completion::MihomoCompletionProvider;
use crate::gutter::{GutterStyle, fold_icon_renderer};
use crate::highlighter::{input_highlighter_factory, is_large_rope};
use crate::language::EditorLanguage;
use crate::overlay::render_overlays;
use crate::theme::{MaterialHighlightTheme, mono_font_family};

const EDITOR_FONT_SIZE_PX: f32 = 13.0;
const EDITOR_LINE_HEIGHT_RATIO: f32 = 1.5;

/// Maximum buffer byte length for exposing the full editor text through OS accessibility
/// (`aria_value` / AccessKit `TextRun`s) on every frame (`32 KiB`).
///
/// Larger documents (e.g. 10,000+ line subscription YAMLs) keep full role, label, and focus
/// accessibility while avoiding per-frame multi-megabyte string clones and Unicode grapheme
/// segmentation across the entire buffer.
pub const A11Y_VALUE_EXPOSE_MAX_BYTES: usize = 32 * 1024;

/// Creates a configured [`EditorState`] for YAML or JavaScript editing in Verve.
///
/// Wires up hybrid Tree-sitter / zero-AST large-YAML syntax highlighting, structural folding,
/// static Mihomo/JS completions, line numbers, search/replace, horizontal scrolling
/// (`soft_wrap(false)` by default to avoid O(N) DirectWrite line wrapping stalls on large
/// subscription profiles), and read-only policy while leaving `gpui-base`'s interactive
/// scrollbars untouched (`set_scrollbar_renderer(None)`).
pub fn create_editor_state(
    language: EditorLanguage,
    initial_value: impl Into<String>,
    readonly: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    let initial = initial_value.into();
    cx.new(|cx| {
        let mut state = EditorState::new(window, cx)
            .language(language)
            .default_value(initial)
            .soft_wrap(false)
            .line_number(true)
            .folding(true)
            .searchable(true)
            .replaceable(!readonly);
        state.ensure_highlighter_factory(input_highlighter_factory());
        state.set_scrollbar_renderer(None);
        state.lsp_mut().completion_provider =
            Some(Rc::new(MihomoCompletionProvider::new(language)));
        if readonly {
            state.set_readonly(true, cx);
        }
        state
    })
}

/// Enables or disables soft word-wrapping on an existing [`EditorState`].
pub fn set_soft_wrap(state: &Entity<EditorState>, wrap: bool, window: &mut Window, cx: &mut App) {
    state.update(cx, |editor, cx| {
        editor.set_soft_wrap(wrap, window, cx);
    });
}

/// Zero-allocation inspection and dirty-checking helpers for [`EditorState`].
///
/// Use these methods instead of `state.value().to_string()` when checking whether a large
/// document has unsaved edits or exceeds Verve's large-document thresholds, avoiding
/// multi-megabyte per-frame heap clones.
pub trait EditorStateExt {
    /// Returns `true` when the editor's rope buffer matches `baseline` byte-for-byte
    /// without allocating a temporary `String`.
    ///
    /// Short-circuits in O(1) when byte lengths differ, then compares rope chunks directly.
    fn equals_str(&self, baseline: &str) -> bool;

    /// Returns `true` when the editor's rope buffer differs from `baseline`, using
    /// zero-allocation chunk comparison.
    fn is_dirty_against(&self, baseline: &str) -> bool {
        !self.equals_str(baseline)
    }

    /// Returns `true` when the editor's current buffer exceeds Verve's large-document
    /// thresholds ([`crate::LARGE_DOCUMENT_MAX_BYTES`] or [`crate::LARGE_DOCUMENT_MAX_LINES`]).
    ///
    /// Matches the `fast_yaml` / large-file mode threshold so toolbars can warn or guard
    /// against enabling `soft_wrap` on multi-megabyte documents.
    fn is_large_document(&self) -> bool;

    /// Returns the current buffer length in UTF-8 bytes in O(1) without allocating.
    fn byte_len(&self) -> usize;

    /// Returns the current buffer line count in O(1) without allocating.
    fn line_count(&self) -> usize;
}

impl EditorStateExt for EditorState {
    fn equals_str(&self, baseline: &str) -> bool {
        let rope = self.text();
        if rope.len() != baseline.len() {
            return false;
        }
        let baseline = baseline.as_bytes();
        let mut offset = 0usize;
        for chunk in rope.chunks() {
            let bytes = chunk.as_bytes();
            if &baseline[offset..offset + bytes.len()] != bytes {
                return false;
            }
            offset += bytes.len();
        }
        offset == baseline.len()
    }

    fn is_large_document(&self) -> bool {
        is_large_rope(self.text())
    }

    fn byte_len(&self) -> usize {
        self.text().len()
    }

    fn line_count(&self) -> usize {
        self.text().lines_len()
    }
}

/// Returns `true` when `state`'s rope buffer matches `baseline` byte-for-byte without allocating.
pub fn editor_equals_str(state: &Entity<EditorState>, baseline: &str, cx: &App) -> bool {
    state.read(cx).equals_str(baseline)
}

/// Returns `true` when `state`'s rope buffer differs from `baseline` without allocating.
pub fn editor_is_dirty(state: &Entity<EditorState>, baseline: &str, cx: &App) -> bool {
    state.read(cx).is_dirty_against(baseline)
}

/// Returns `true` when `state`'s current buffer exceeds Verve's large-document thresholds
/// ([`crate::LARGE_DOCUMENT_MAX_BYTES`] or [`crate::LARGE_DOCUMENT_MAX_LINES`]).
pub fn editor_is_large_document(state: &Entity<EditorState>, cx: &App) -> bool {
    state.read(cx).is_large_document()
}

/// Material Design 3 native YAML/JavaScript code editor built directly on `gpui-base`.
#[derive(IntoElement)]
pub struct CodeEditor {
    id: ElementId,
    state: Entity<EditorState>,
    style: StyleRefinement,
    gutter_style: GutterStyle,
    readonly: Option<bool>,
    disabled: Option<bool>,
    bordered: bool,
    show_gutter: Option<bool>,
    aria_label: Option<SharedString>,
    min_height: Option<Length>,
    height: Option<DefiniteLength>,
}

impl CodeEditor {
    /// Creates a new [`CodeEditor`] bound to `state`.
    pub fn new(id: impl Into<ElementId>, state: &Entity<EditorState>) -> Self {
        Self {
            id: id.into(),
            state: state.clone(),
            style: StyleRefinement::default(),
            gutter_style: GutterStyle::default(),
            readonly: None,
            disabled: None,
            bordered: false,
            show_gutter: None,
            aria_label: None,
            min_height: None,
            height: None,
        }
    }

    /// Sets whether the editor is read-only (focusable and copyable, but non-editable).
    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = Some(readonly);
        self
    }

    /// Sets whether the editor is disabled (non-interactive).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = Some(disabled);
        self
    }

    /// Controls whether the Material 3 outline border is drawn around the container when unfocused
    /// (default `false`; focused state always highlights with a `2px` primary ring).
    pub fn bordered(mut self, bordered: bool) -> Self {
        self.bordered = bordered;
        self
    }

    /// Sets the accessible label exposed to assistive technologies.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Sets the minimum height of the editor container.
    pub fn min_h(mut self, height: impl Into<Length>) -> Self {
        self.min_height = Some(height.into());
        self
    }

    /// Sets an explicit height for the editor container.
    pub fn h(mut self, height: impl Into<DefiniteLength>) -> Self {
        self.height = Some(height.into());
        self
    }

    /// Overrides line-number gutter styling properties for this editor frame.
    pub fn gutter_style(mut self, style: GutterStyle) -> Self {
        self.gutter_style.apply_overrides(style);
        self
    }

    /// Controls whether the line-number gutter is displayed.
    pub fn show_gutter(mut self, show: bool) -> Self {
        self.show_gutter = Some(show);
        self
    }
}

impl Styled for CodeEditor {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for CodeEditor {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let highlight_theme = MaterialHighlightTheme::cached_for_cx(cx);
        let mono_font = mono_font_family(cx);

        let selection_alpha = if tokens.is_dark { 0.34 } else { 0.22 };
        let active_line_bg = if tokens.is_dark {
            tokens.surface_container_low.opacity(0.65)
        } else {
            tokens.surface_container_low.opacity(0.85)
        };

        let editor_style = InputEditorStyle {
            foreground: tokens.on_surface,
            muted_foreground: tokens.on_surface_variant,
            background: tokens.surface_container_lowest,
            border: tokens.outline_variant,
            selection: tokens.primary.opacity(selection_alpha),
            caret: tokens.primary,
            diagnostics: DiagnosticColors {
                error: tokens.error,
                warning: tokens.warning,
                info: tokens.primary,
                hint: tokens.on_surface_variant,
            },
            highlight_styles: highlight_theme,
            editor_invisible: Some(tokens.on_surface_variant.opacity(0.28)),
            editor_active_line: Some(active_line_bg),
            editor_gutter_background: Some(tokens.surface_container_lowest),
            fold_icon_renderer: Some(fold_icon_renderer(tokens)),
        };

        let show_gutter = self.show_gutter;
        let disabled_override = self.disabled;
        let readonly_override = self.readonly;
        let aria_label = self.aria_label.clone();

        self.state.update(cx, |state, cx| {
            state.ensure_highlighter_factory(input_highlighter_factory());
            state.set_scrollbar_renderer(None);
            state.set_editor_style(editor_style);
            state.set_editor_paddings(Edges {
                top: px(8.0),
                right: px(12.0),
                bottom: px(8.0),
                left: px(8.0),
            });
            if let Some(disabled) = disabled_override {
                state.set_disabled(disabled, cx);
            }
            if let Some(readonly) = readonly_override {
                state.set_readonly(readonly, cx);
            }
            if let Some(show) = show_gutter {
                state.set_line_number(show, window, cx);
            }
            let placeholder = {
                let raw = state.presentation().placeholder().clone();
                (!raw.is_empty()).then_some(raw)
            };
            let expose_value = state.text().len() <= A11Y_VALUE_EXPOSE_MAX_BYTES;
            state.set_accessibility(
                InputAccessibility::new(Some(Role::MultilineTextInput))
                    .with_label(aria_label.or_else(|| placeholder.clone()))
                    .with_placeholder(placeholder)
                    .with_value_exposed(expose_value),
            );
        });

        let overlays = render_overlays(&self.state, window, cx);

        let (disabled, is_focused) = {
            let state = self.state.read(cx);
            let pres = state.presentation();
            let disabled = pres.is_disabled();
            let focused = !disabled && pres.focus_handle().is_focused(window);
            (disabled, focused)
        };

        let frame_focus_handle = window
            .use_keyed_state(
                ("verve-editor-frame-focus", self.state.entity_id()),
                cx,
                |_, cx| cx.focus_handle(),
            )
            .read(cx)
            .clone();
        let focused = !disabled && (is_focused || frame_focus_handle.contains_focused(window, cx));

        let bg = if disabled {
            tokens.surface_container_lowest.opacity(0.6)
        } else {
            tokens.surface_container_lowest
        };

        let mut frame =
            InputBase::new(self.id)
                .role(RoleOverride::Presentational)
                .semantic_owner(self.state.entity_id())
                .focused(focused)
                .disabled(disabled)
                .track_focus(&frame_focus_handle)
                .relative()
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .rounded(px(16.0))
                .bg(bg)
                .font_family(mono_font)
                .text_size(px(EDITOR_FONT_SIZE_PX))
                .line_height(relative(EDITOR_LINE_HEIGHT_RATIO))
                .text_color(tokens.on_surface)
                .when(focused, |this| this.border_2().border_color(tokens.primary))
                .when(!focused && self.bordered, |this| {
                    this.border_1().border_color(tokens.outline_variant)
                })
                .when_some(self.min_height, |this, min_h| this.min_h(min_h))
                .when_some(self.height, |this, h| this.h(h))
                .children(overlays.search)
                .child(div().relative().flex_1().min_h_0().w_full().child(
                    BaseEditor::new(&self.state).with_line_number_renderer(self.gutter_style),
                ))
                .children(overlays.floating);

        frame.style().refine(&self.style);
        frame
    }
}
