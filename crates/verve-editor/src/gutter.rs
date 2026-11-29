//! Material Design 3 line-number gutter and fold-chevron renderer for `gpui-base`.

use std::rc::Rc;

use gpui::{
    AbsoluteLength, App, Font, Hsla, IntoElement as _, ParentElement as _, Pixels, ShapedLine,
    SharedString, Styled as _, TextRun, TextStyle, Window, div, px,
};
use gpui_base::input::{EditorLineNumberRenderer, FoldIconRenderer};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{ThemeTokens, theme_tokens};

use crate::theme::symbol_icon;

/// Material Design 3 line-number gutter presentation.
///
/// Unspecified properties inherit the editor's body typography and Material 3 theme colors
/// (`on_surface_variant` at 65% opacity for inactive rows, `on_surface` for the active row).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GutterStyle {
    gap: Option<AbsoluteLength>,
    line_number_color: Option<Hsla>,
    active_line_number_color: Option<Hsla>,
    line_number_font_family: Option<SharedString>,
    line_number_font_size: Option<AbsoluteLength>,
}

impl GutterStyle {
    /// Sets the gap between the gutter (after any fold chevrons) and the editor body text.
    pub fn with_gap(mut self, gap: impl Into<AbsoluteLength>) -> Self {
        self.gap = Some(gap.into());
        self
    }

    /// Sets the ink color for inactive line numbers.
    pub fn with_line_number_color(mut self, color: Hsla) -> Self {
        self.line_number_color = Some(color);
        self
    }

    /// Sets the ink color for the active line's number.
    pub fn with_active_line_number_color(mut self, color: Hsla) -> Self {
        self.active_line_number_color = Some(color);
        self
    }

    /// Overrides the line-number font family independently of the editor body font.
    pub fn with_line_number_font_family(mut self, family: impl Into<SharedString>) -> Self {
        self.line_number_font_family = Some(family.into());
        self
    }

    /// Overrides the line-number font size without changing the editor row height.
    pub fn with_line_number_font_size(mut self, size: impl Into<AbsoluteLength>) -> Self {
        self.line_number_font_size = Some(size.into());
        self
    }

    /// Returns the explicitly configured gutter gap, if any.
    pub const fn gap(&self) -> Option<AbsoluteLength> {
        self.gap
    }

    /// Returns the explicitly configured inactive line-number color, if any.
    pub const fn line_number_color(&self) -> Option<Hsla> {
        self.line_number_color
    }

    /// Returns the explicitly configured active line-number color, if any.
    pub const fn active_line_number_color(&self) -> Option<Hsla> {
        self.active_line_number_color
    }

    /// Returns the explicitly configured line-number font family, if any.
    pub fn line_number_font_family(&self) -> Option<&SharedString> {
        self.line_number_font_family.as_ref()
    }

    /// Returns the explicitly configured line-number font size, if any.
    pub const fn line_number_font_size(&self) -> Option<AbsoluteLength> {
        self.line_number_font_size
    }

    pub(crate) fn apply_overrides(&mut self, overrides: Self) {
        self.gap = overrides.gap.or(self.gap);
        self.line_number_color = overrides.line_number_color.or(self.line_number_color);
        self.active_line_number_color = overrides
            .active_line_number_color
            .or(self.active_line_number_color);
        if let Some(family) = overrides.line_number_font_family {
            self.line_number_font_family = Some(family);
        }
        self.line_number_font_size = overrides
            .line_number_font_size
            .or(self.line_number_font_size);
    }

    pub(crate) fn resolve_gap(&self, rem_size: Pixels) -> Pixels {
        self.gap
            .unwrap_or_else(|| px(8.0).into())
            .to_pixels(rem_size)
    }

    pub(crate) fn resolve_text_style(&self, body: &TextStyle) -> TextStyle {
        let mut style = body.clone();
        if let Some(family) = &self.line_number_font_family {
            style.font_family = family.clone();
        }
        if let Some(size) = self.line_number_font_size {
            style.font_size = size;
        }
        style
    }
}

impl EditorLineNumberRenderer for GutterStyle {
    fn measure_line_numbers(
        &self,
        digit_count: usize,
        body_style: &TextStyle,
        window: &Window,
    ) -> (Pixels, Pixels) {
        let gap = self.resolve_gap(window.rem_size());
        if digit_count == 0 {
            return (px(0.0), gap);
        }
        let style = self.resolve_text_style(body_style);
        let font_size = style.font_size.to_pixels(window.rem_size());
        let font_id = window.text_system().resolve_font(&style.font());
        let digit_width = "0123456789"
            .chars()
            .map(|digit| window.text_system().layout_width(font_id, font_size, digit))
            .fold(px(0.0), Pixels::max);
        (digit_width * digit_count, gap)
    }

    fn resolve_line_number_baseline_offset(
        &self,
        body_style: &TextStyle,
        window: &Window,
    ) -> Pixels {
        let number_style = self.resolve_text_style(body_style);
        let text_system = window.text_system();
        let line_height = window.line_height();
        let baseline = |style: &TextStyle| {
            let size = style.font_size.to_pixels(window.rem_size());
            let font_id = text_system.resolve_font(&style.font());
            let ascent = text_system.ascent(font_id, size);
            let descent = text_system.descent(font_id, size).abs();
            (line_height - ascent - descent) / 2.0 + ascent
        };
        baseline(body_style) - baseline(&number_style)
    }

    fn shape_line_number(
        &self,
        number: usize,
        is_active: bool,
        body_style: &TextStyle,
        window: &Window,
        cx: &App,
    ) -> ShapedLine {
        let tokens = theme_tokens(cx);
        let color = if is_active {
            self.active_line_number_color.unwrap_or(tokens.on_surface)
        } else {
            self.line_number_color
                .unwrap_or_else(|| tokens.on_surface_variant.opacity(0.65))
        };
        let label: SharedString = number.to_string().into();
        let run = TextRun {
            len: label.len(),
            font: Font {
                family: self
                    .line_number_font_family
                    .as_ref()
                    .unwrap_or(&body_style.font_family)
                    .clone(),
                features: body_style.font_features.clone(),
                fallbacks: body_style.font_fallbacks.clone(),
                weight: body_style.font_weight,
                style: body_style.font_style,
            },
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window.text_system().shape_line(
            label,
            self.line_number_font_size
                .unwrap_or(body_style.font_size)
                .to_pixels(window.rem_size()),
            &[run],
            None,
        )
    }
}

/// Builds a Material Design 3 fold-chevron renderer using `KEYBOARD_ARROW_RIGHT` and `KEYBOARD_ARROW_DOWN`.
pub(crate) fn fold_icon_renderer(tokens: ThemeTokens) -> FoldIconRenderer {
    Rc::new(move |_ix, is_folded| {
        let symbol = if is_folded {
            Symbol::KEYBOARD_ARROW_RIGHT
        } else {
            Symbol::KEYBOARD_ARROW_DOWN
        };
        let tint = if is_folded {
            tokens.primary
        } else {
            tokens.on_surface_variant.opacity(0.75)
        };
        div()
            .w(px(14.0))
            .h(px(14.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .text_color(tint)
            .child(symbol_icon(symbol).size(px(14.0)).color_override(tint))
            .into_any_element()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgb;

    #[test]
    fn gutter_style_applies_partial_overrides() {
        let normal: Hsla = rgb(0x707070).into();
        let active: Hsla = rgb(0xffffff).into();
        let mut style = GutterStyle::default()
            .with_gap(px(10.0))
            .with_line_number_color(normal)
            .with_active_line_number_color(active);
        style.apply_overrides(GutterStyle::default().with_gap(px(4.0)));
        assert_eq!(style.gap(), Some(px(4.0).into()));
        assert_eq!(style.line_number_color(), Some(normal));
        assert_eq!(style.active_line_number_color(), Some(active));
    }
}
