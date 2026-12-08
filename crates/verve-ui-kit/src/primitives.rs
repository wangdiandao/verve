//! Stateless Material 3 Expressive primitive components for Verve.

use gpui::{
    AnyElement, App, Div, IntoElement, ParentElement, RenderOnce, SharedString, Styled, Window,
    div, px,
};
use gpui_material::Text;

pub use crate::editorial::{
    AnimatedChevron, AnimatedDisclosure, DisclosureReveal, DockDivider, EditorialHeader,
    EmptyCanvas, FloatingActionDock, HeroTogglePill, HeroToggleTone, ModeButtonGroup, ModeOption,
    MorphLoader, OverlayScrollbar, PageCanvas, SegmentedGroup, SegmentedPosition, SegmentedRow,
    SharedAxisTransition, SoftBurstEmblem, TonalPill, TonalPillTone, WavyQuotaBar,
};
use crate::format::push_u64;
use crate::theme::{LatencyBand, with_theme_tokens};

/// Wraps a `gpui_material::ButtonGroup` (which internally applies `w_full()`) so it shrink-wraps
/// cleanly to its intrinsic content width inside horizontal headers and toolbars.
pub fn segmented_group(group: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .child(group)
}

/// Compact latency pill displaying `"42 ms"` or `"--"` tinted by [`LatencyBand`], or `"…"`
/// while a test is in flight.
#[derive(IntoElement)]
pub struct LatencyBadge {
    delay_ms: Option<u16>,
    testing: bool,
}

impl LatencyBadge {
    /// Creates a latency badge for an optional delay measurement in milliseconds.
    pub const fn new(delay_ms: Option<u16>) -> Self {
        Self {
            delay_ms,
            testing: false,
        }
    }

    /// Shows the pending state instead of the delay while a latency test is in flight.
    #[must_use]
    pub const fn testing(mut self, testing: bool) -> Self {
        self.testing = testing;
        self
    }

    /// Returns the measured delay in milliseconds, if available.
    pub const fn delay_ms(&self) -> Option<u16> {
        self.delay_ms
    }

    /// Returns the resolved [`LatencyBand`] for this badge ([`LatencyBand::Unavailable`] while
    /// testing).
    pub const fn band(&self) -> LatencyBand {
        if self.testing {
            LatencyBand::Unavailable
        } else {
            LatencyBand::from_delay_ms(self.delay_ms)
        }
    }

    /// Formats the badge display string (`"<ms> ms"`, `"--"`, or `"…"` while testing).
    pub fn formatted_text(&self) -> String {
        if self.testing {
            return TESTING_TEXT.to_owned();
        }
        match self.delay_ms {
            Some(ms) => {
                let mut out = String::with_capacity(8);
                push_u64(&mut out, u64::from(ms));
                out.push_str(" ms");
                out
            }
            None => "--".to_owned(),
        }
    }

    /// Formats the badge display text as a [`SharedString`], avoiding heap allocation for `None`.
    pub fn formatted_shared_text(&self) -> SharedString {
        if self.testing {
            return SharedString::new_static(TESTING_TEXT);
        }
        match self.delay_ms {
            Some(_) => self.formatted_text().into(),
            None => SharedString::new_static("--"),
        }
    }
}

/// Badge text while a latency test is in flight.
const TESTING_TEXT: &str = "…";

impl RenderOnce for LatencyBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (bg_color, text_color) =
            with_theme_tokens(cx, |tokens| self.band().badge_colors(tokens));

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(px(10.0))
            .py(px(3.0))
            .rounded_full()
            .bg(bg_color)
            .child(
                Text::label_medium(self.formatted_shared_text())
                    .emphasized(true)
                    .color_override(text_color),
            )
    }
}

/// Standardized vertical body container for `SideSheet` views.
///
/// `gpui_material::Sheet` already applies `24px` horizontal padding around its surface, so
/// [`SheetBody`] deliberately adds zero extra horizontal padding to keep content flush with
/// the sheet header title.
#[derive(IntoElement)]
pub struct SheetBody {
    children: Vec<AnyElement>,
}

impl Default for SheetBody {
    fn default() -> Self {
        Self::new()
    }
}

impl SheetBody {
    /// Creates an empty standardized sheet body container.
    pub fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }
}

impl ParentElement for SheetBody {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SheetBody {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .pt(px(4.0))
            .children(self.children)
    }
}

/// Standardized right-aligned action footer row for `SideSheet` views.
#[derive(IntoElement)]
pub struct SheetFooter {
    children: Vec<AnyElement>,
}

impl Default for SheetFooter {
    fn default() -> Self {
        Self::new()
    }
}

impl SheetFooter {
    /// Creates an empty right-aligned sheet footer row.
    pub fn new() -> Self {
        Self {
            children: Vec::new(),
        }
    }
}

impl ParentElement for SheetFooter {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SheetFooter {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .pt(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .children(self.children)
    }
}
