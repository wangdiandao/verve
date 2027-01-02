//! Stateless Material 3 Expressive primitive components for Verve.

use std::rc::Rc;
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, AnyElement, App, Div, ElementId, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::foundation::{current_material_theme, is_activation_key, motion_duration};
use gpui_material::theme::{MotionKind, MotionSpeed};
use gpui_material::{Text, Tooltip};

pub use crate::editorial::{
    AnimatedChevron, AnimatedDisclosure, DisclosureReveal, DockDivider, EditorialHeader,
    EmptyCanvas, FloatingActionDock, HeroTogglePill, HeroToggleTone, ModeButtonGroup, ModeOption,
    MorphLoader, PageCanvas, SegmentedGroup, SegmentedPosition, SegmentedRow, SharedAxisTransition,
    SoftBurstEmblem, TonalPill, TonalPillTone, WavyQuotaBar, editorial_collapsible, lerp_hsla,
};
use crate::format::push_u64;
use crate::theme::{LatencyBand, UiDensity, with_theme_tokens};

type BadgeClickHandler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

struct LatencyCrossfadeState {
    last_band: LatencyBand,
    painted_bg: Hsla,
    painted_fg: Hsla,
    from_bg: Hsla,
    from_fg: Hsla,
    started_at: Option<Instant>,
}

/// Wraps a horizontal segmented control in a non-stretching flex container clamped to its parent's
/// width. For [`gpui_material::ButtonGroup`], prefer native
/// [`gpui_material::ButtonGroupWidth::FitContent`].
pub fn segmented_group(group: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .max_w_full()
        .items_center()
        .child(group)
}

/// Four-state display representation for [`LatencyBadge`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LatencyDisplayState {
    /// Node has not been tested yet (`"--"`).
    #[default]
    Untested,
    /// Node responded with a measured round-trip delay in milliseconds (`"<ms> ms"`).
    Measured(u16),
    /// Most recent probe timed out, rendered with the supplied localized label.
    Timeout(SharedString),
    /// Most recent probe failed with a non-timeout error, rendered with the supplied localized label.
    Error(SharedString),
}

impl LatencyDisplayState {
    /// Returns the measured delay in milliseconds if [`Self::Measured`].
    pub const fn measured_ms(&self) -> Option<u16> {
        match self {
            Self::Measured(ms) => Some(*ms),
            Self::Untested | Self::Timeout(_) | Self::Error(_) => None,
        }
    }

    /// Returns the [`LatencyBand`] for this display state.
    pub const fn band(&self) -> LatencyBand {
        match self {
            Self::Untested => LatencyBand::Unavailable,
            Self::Measured(ms) => LatencyBand::from_delay_ms(Some(*ms)),
            Self::Timeout(_) => LatencyBand::Timeout,
            Self::Error(_) => LatencyBand::Error,
        }
    }
}

/// Compact latency pill displaying `"42 ms"`, `"--"`, timeout/error labels tinted by
/// [`LatencyBand`], or `"…"` while a test is in flight.
///
/// Optionally accepts a [`LatencyDisplayState`] via [`Self::state`], render-time staleness
/// dimming via [`Self::stale`] (zero background timers, `0fps` idle), an [`ElementId`] (enabling
/// a short `Effects/Fast` color crossfade when transitioning between latency bands, `0fps` once
/// settled, respecting `cx.reduce_motion()`), a [`Self::tooltip`], and an [`Self::on_click`]
/// handler for click-to-probe interactions.
#[derive(IntoElement)]
pub struct LatencyBadge {
    state: LatencyDisplayState,
    testing: bool,
    stale: bool,
    disabled: bool,
    id: Option<ElementId>,
    tooltip: Option<SharedString>,
    on_click: Option<BadgeClickHandler>,
}

impl LatencyBadge {
    /// Creates a latency badge for an optional delay measurement in milliseconds.
    pub const fn new(delay_ms: Option<u16>) -> Self {
        let state = match delay_ms {
            Some(ms) => LatencyDisplayState::Measured(ms),
            None => LatencyDisplayState::Untested,
        };
        Self {
            state,
            testing: false,
            stale: false,
            disabled: false,
            id: None,
            tooltip: None,
            on_click: None,
        }
    }

    /// Sets the four-state [`LatencyDisplayState`] (`Untested`, `Measured`, `Timeout`, `Error`).
    #[must_use]
    pub fn state(mut self, state: LatencyDisplayState) -> Self {
        self.state = state;
        self
    }

    /// Shows the pending state instead of the delay while a latency test is in flight.
    #[must_use]
    pub const fn testing(mut self, testing: bool) -> Self {
        self.testing = testing;
        self
    }

    /// Applies subtle dimmed styling (`opacity(0.68)`) when the measurement is stale (e.g. older
    /// than 30 minutes) without changing layout geometry or scheduling background timers.
    #[must_use]
    pub const fn stale(mut self, stale: bool) -> Self {
        self.stale = stale;
        self
    }

    /// Disables click interaction when `true` (only meaningful when [`Self::on_click`] is set).
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Assigns a stable [`ElementId`] for smooth band color crossfades, click handling, tooltips,
    /// and test-support queries.
    #[must_use]
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Attaches a plain [`Tooltip`] to the latency pill.
    #[must_use]
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Makes the latency pill interactive (for example, click-to-probe a proxy node).
    ///
    /// Click events stop propagation so embedding an interactive [`LatencyBadge`] inside a
    /// selectable row or card does not trigger the parent's selection callback.
    #[must_use]
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// Returns the measured delay in milliseconds, if available.
    pub const fn delay_ms(&self) -> Option<u16> {
        self.state.measured_ms()
    }

    /// Returns `true` when this badge is marked stale.
    pub const fn is_stale(&self) -> bool {
        self.stale
    }

    /// Returns the resolved [`LatencyBand`] for this badge ([`LatencyBand::Unavailable`] while
    /// testing).
    pub const fn band(&self) -> LatencyBand {
        if self.testing {
            LatencyBand::Unavailable
        } else {
            self.state.band()
        }
    }

    /// Formats the badge display string (`"<ms> ms"`, `"--"`, timeout/error label, or `"…"` while testing).
    pub fn formatted_text(&self) -> String {
        if self.testing {
            return TESTING_TEXT.to_owned();
        }
        match &self.state {
            LatencyDisplayState::Measured(ms) => {
                let mut out = String::with_capacity(8);
                push_u64(&mut out, u64::from(*ms));
                out.push_str(" ms");
                out
            }
            LatencyDisplayState::Untested => "--".to_owned(),
            LatencyDisplayState::Timeout(label) | LatencyDisplayState::Error(label) => {
                label.to_string()
            }
        }
    }

    /// Formats the badge display text as a [`SharedString`], avoiding heap allocation for `Untested`.
    pub fn formatted_shared_text(&self) -> SharedString {
        if self.testing {
            return SharedString::new_static(TESTING_TEXT);
        }
        match &self.state {
            LatencyDisplayState::Measured(_) => self.formatted_text().into(),
            LatencyDisplayState::Untested => SharedString::new_static("--"),
            LatencyDisplayState::Timeout(label) | LatencyDisplayState::Error(label) => {
                label.clone()
            }
        }
    }
}

/// Badge text while a latency test is in flight.
const TESTING_TEXT: &str = "…";

fn resolve_crossfaded_colors(
    id: &ElementId,
    band: LatencyBand,
    target_bg: Hsla,
    target_fg: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> (Hsla, Hsla) {
    if cx.reduce_motion() {
        return (target_bg, target_fg);
    }

    let state = window.use_keyed_state((id.clone(), "__verve-latency-fade"), cx, |_, _| {
        LatencyCrossfadeState {
            last_band: band,
            painted_bg: target_bg,
            painted_fg: target_fg,
            from_bg: target_bg,
            from_fg: target_fg,
            started_at: None,
        }
    });

    // Fast path: 0fps idle, zero state mutation when settled and colors match.
    {
        let current = state.read(cx);
        if current.started_at.is_none() && current.last_band == band {
            if current.painted_bg == target_bg && current.painted_fg == target_fg {
                return (target_bg, target_fg);
            }
            // Theme switched while settled: snap painted colors without starting a crossfade.
            state.update(cx, |s, _| {
                s.painted_bg = target_bg;
                s.painted_fg = target_fg;
            });
            return (target_bg, target_fg);
        }
    }

    let visible = window.is_visible();
    let duration = motion_duration(current_material_theme(window, cx).motion.spec(
        MotionKind::Effects,
        MotionSpeed::Fast,
        false,
    ));
    let now = cx.background_executor().now();

    let (bg, fg, running) = state.update(cx, |s, _| {
        if s.last_band != band {
            s.from_bg = s.painted_bg;
            s.from_fg = s.painted_fg;
            s.last_band = band;
            s.started_at = if visible && !duration.is_zero() {
                Some(now)
            } else {
                None
            };
        }

        let Some(started_at) = s.started_at else {
            s.painted_bg = target_bg;
            s.painted_fg = target_fg;
            return (target_bg, target_fg, false);
        };

        if !visible || duration.is_zero() {
            s.started_at = None;
            s.painted_bg = target_bg;
            s.painted_fg = target_fg;
            return (target_bg, target_fg, false);
        }

        let raw = (now.saturating_duration_since(started_at).as_secs_f32()
            / duration.as_secs_f32())
        .clamp(0.0, 1.0);
        if raw >= 1.0 {
            s.started_at = None;
            s.painted_bg = target_bg;
            s.painted_fg = target_fg;
            return (target_bg, target_fg, false);
        }

        let eased = 1.0 - (1.0 - raw).powi(3);
        let bg = lerp_hsla(s.from_bg, target_bg, eased);
        let fg = lerp_hsla(s.from_fg, target_fg, eased);
        s.painted_bg = bg;
        s.painted_fg = fg;
        (bg, fg, true)
    });

    if running && visible {
        window.request_animation_frame();
    }
    (bg, fg)
}

impl RenderOnce for LatencyBadge {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let band = self.band();
        let (target_bg, target_fg) = with_theme_tokens(cx, |tokens| band.badge_colors(tokens));
        let (bg_color, text_color) = match self.id.as_ref() {
            Some(id) => resolve_crossfaded_colors(id, band, target_bg, target_fg, window, cx),
            None => (target_bg, target_fg),
        };
        let label = self.formatted_shared_text();

        let base = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(px(10.0))
            .py(px(3.0))
            .rounded_full()
            .bg(bg_color)
            .when(
                self.stale && !self.testing && !(self.disabled && self.on_click.is_some()),
                |el| el.opacity(0.68),
            )
            .child(
                Text::label_medium(label.clone())
                    .emphasized(true)
                    .color_override(text_color),
            );

        let interactive = self.on_click.is_some() && !self.disabled;
        let needs_id = self.id.is_some() || self.on_click.is_some() || self.tooltip.is_some();
        if !needs_id {
            return base.into_any_element();
        }

        let elem_id = self
            .id
            .unwrap_or_else(|| ElementId::Name(SharedString::new_static("latency-badge")));
        let aria_label = self.tooltip.clone().unwrap_or(label);
        let hover_bg = bg_color.blend(text_color.opacity(0.10));

        let mut pill = base
            .id(elem_id.clone())
            .when(self.disabled && self.on_click.is_some(), |el| {
                el.opacity(0.6)
            })
            .when(interactive, |el| {
                el.role(Role::Button)
                    .aria_label(aria_label)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
            });

        if interactive && let Some(handler) = self.on_click {
            let key_handler = Rc::clone(&handler);
            let a11y_handler = Rc::clone(&handler);
            pill = pill
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    handler(window, cx);
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    if is_activation_key(ev) {
                        cx.stop_propagation();
                        key_handler(window, cx);
                    }
                })
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    a11y_handler(window, cx);
                });
        }

        #[cfg(any(test, feature = "test-support"))]
        let pill = pill.test_support();

        match self.tooltip {
            Some(tip) => Tooltip::plain((elem_id, "tooltip"), pill, tip).into_any_element(),
            None => pill.into_any_element(),
        }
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let step =
            UiDensity::from_material_density(current_material_theme(window, cx).layout.density)
                .spacing_step();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(if window.viewport_size().height < px(600.0) {
                8.0
            } else {
                14.0 + step * 3.0
            }))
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
            .pt(px(8.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .children(self.children)
    }
}
