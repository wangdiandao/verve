//! Stateless Material 3 Expressive primitive components for Verve.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt;
use gpui_material::theme::ColorRole;
use gpui_material::{Switch, Text};

pub use crate::editorial::{
    DockDivider, EditorialHeader, EmptyCanvas, FloatingActionDock, HeroTogglePill, HeroToggleTone,
    ModeButtonGroup, ModeOption, MorphLoader, PageCanvas, SegmentedGroup, SegmentedPosition,
    SegmentedRow, SoftBurstEmblem, TonalPill, TonalPillTone, WavyQuotaBar,
};
use crate::format::push_u64;
use crate::theme::{KernelHealthState, LatencyBand, role_color, theme_tokens, with_theme_tokens};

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

type SegmentedSelectHandler = Rc<dyn Fn(&SharedString, &mut Window, &mut App) + 'static>;

/// Single option inside a [`SegmentedControl`].
#[derive(Debug, Clone)]
pub struct SegmentedItem {
    /// Stable identifier emitted when selected and used to derive the segment's [`ElementId`].
    pub id: SharedString,
    /// Localized display label rendered inside the segment.
    pub label: SharedString,
}

impl SegmentedItem {
    /// Creates a new [`SegmentedItem`] with a stable `id` and display `label`.
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

/// Intrinsic-width Material 3 connected segmented control that never stretches to `100%` width
/// and never gets stuck in overflow when localized labels change width at runtime.
#[derive(IntoElement)]
pub struct SegmentedControl {
    id: ElementId,
    aria_label: SharedString,
    items: Vec<SegmentedItem>,
    selected: SharedString,
    on_select: Option<SegmentedSelectHandler>,
}

impl SegmentedControl {
    /// Creates a connected [`SegmentedControl`] with accessible `aria_label` and `items`.
    pub fn new(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        items: impl IntoIterator<Item = SegmentedItem>,
    ) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            items: items.into_iter().collect(),
            selected: SharedString::default(),
            on_select: None,
        }
    }

    /// Marks the item matching `selected_id` as currently active.
    pub fn selected(mut self, selected_id: impl Into<SharedString>) -> Self {
        self.selected = selected_id.into();
        self
    }

    /// Registers a callback invoked when a segment is clicked.
    pub fn on_select(
        mut self,
        handler: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SegmentedControl {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let group_id = self.id;
        let on_select = self.on_select;
        let mut group = div()
            .id(group_id.clone())
            .role(Role::Group)
            .aria_label(self.aria_label)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .h(px(32.0))
            .rounded_full()
            .border_1()
            .border_color(tokens.outline_variant)
            .bg(tokens.surface_container_low)
            .overflow_hidden();

        let item_count = self.items.len();
        for (index, item) in self.items.into_iter().enumerate() {
            if index > 0 {
                group = group.child(div().w(px(1.0)).h_full().bg(tokens.outline_variant));
            }
            let is_selected = item.id == self.selected;
            let is_first = index == 0;
            let is_last = index + 1 == item_count;
            let item_id = ElementId::from((group_id.clone(), item.id.clone()));
            let hover_bg = if is_selected {
                tokens.primary
            } else {
                tokens.surface_container_high
            };
            let selected_id = item.id.clone();
            let handler = on_select.clone();

            let mut seg = div()
                .id(item_id)
                .role(Role::Tab)
                .aria_label(item.label.clone())
                .aria_selected(is_selected)
                .h_full()
                .px(px(12.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(if is_selected {
                    tokens.primary
                } else {
                    gpui::transparent_black()
                })
                .hover(move |s| s.bg(hover_bg))
                .text_xs()
                .font_weight(if is_selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_selected {
                    tokens.on_primary
                } else {
                    tokens.on_surface_variant
                })
                .on_click(move |_, window, cx| {
                    if let Some(cb) = &handler {
                        cb(&selected_id, window, cx);
                    }
                })
                .child(item.label);

            if is_first {
                seg = seg.rounded_l_full();
            }
            if is_last {
                seg = seg.rounded_r_full();
            }

            #[cfg(any(test, feature = "test-support"))]
            let seg = seg.test_support();

            group = group.child(seg);
        }

        #[cfg(any(test, feature = "test-support"))]
        return group.test_support().into_any_element();

        #[cfg(not(any(test, feature = "test-support")))]
        group.into_any_element()
    }
}

/// Rounded Material 3 section container (`surface_container_low`, `16px` radius, `1px` outline).
#[derive(IntoElement)]
pub struct SectionCard {
    title: Option<SharedString>,
    subtitle: Option<SharedString>,
    header_trailing: Option<AnyElement>,
    full_height: bool,
    children: Vec<AnyElement>,
}

impl Default for SectionCard {
    fn default() -> Self {
        Self::new()
    }
}

impl SectionCard {
    /// Creates an empty Material 3 section card.
    pub fn new() -> Self {
        Self {
            title: None,
            subtitle: None,
            header_trailing: None,
            full_height: false,
            children: Vec::new(),
        }
    }

    /// Sets an optional card title rendered in the top header row.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets an optional muted subtitle rendered below [`Self::title`].
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Sets an optional trailing action or badge element aligned to the header's right edge.
    pub fn header_trailing(mut self, trailing: impl IntoElement) -> Self {
        self.header_trailing = Some(trailing.into_any_element());
        self
    }

    /// Stretches the card to fill its parent container's height (`h_full()`).
    pub fn full_height(mut self) -> Self {
        self.full_height = true;
        self
    }
}

impl ParentElement for SectionCard {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SectionCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(16.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .when(self.full_height, Styled::h_full);

        let has_header =
            self.title.is_some() || self.subtitle.is_some() || self.header_trailing.is_some();

        if has_header {
            let mut title_col = div().flex().flex_col().gap(px(2.0));
            if let Some(title) = self.title {
                title_col = title_col.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.on_surface)
                        .child(title),
                );
            }
            if let Some(subtitle) = self.subtitle {
                title_col = title_col.child(
                    div()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(subtitle),
                );
            }

            let mut header = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(title_col);

            if let Some(trailing) = self.header_trailing {
                header = header.child(trailing);
            }

            card = card.child(header);
        }

        if !self.children.is_empty() {
            card = card.children(self.children);
        }

        card
    }
}

/// Compact pill displaying a colored status dot and kernel health label.
#[derive(IntoElement)]
pub struct HealthIndicator {
    state: KernelHealthState,
    label: Option<SharedString>,
}

impl HealthIndicator {
    /// Creates a status indicator for `state` using its default label.
    pub fn new(state: KernelHealthState) -> Self {
        Self { state, label: None }
    }

    /// Overrides the displayed status text (e.g. for localized labels or kernel version suffixes).
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }
}

impl RenderOnce for HealthIndicator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (dot_color, bg_color, text_color) =
            with_theme_tokens(cx, |tokens| self.state.pill_colors(tokens));
        let text = self
            .label
            .unwrap_or_else(|| SharedString::new_static(self.state.default_label()));

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(bg_color)
            .child(div().size(px(8.0)).rounded_full().bg(dot_color))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(text_color)
                    .child(text),
            )
    }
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

/// Compact key-value telemetry tile for rates, totals, memory usage, and ports.
#[derive(IntoElement)]
pub struct MetricTile {
    label: SharedString,
    value: SharedString,
    sublabel: Option<SharedString>,
    value_role: Option<ColorRole>,
}

impl MetricTile {
    /// Creates a metric tile with a muted label and prominent value.
    pub fn new(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            sublabel: None,
            value_role: None,
        }
    }

    /// Sets an optional secondary line beneath the metric value.
    pub fn sublabel(mut self, sublabel: impl Into<SharedString>) -> Self {
        self.sublabel = Some(sublabel.into());
        self
    }

    /// Overrides the metric value text color using a Material [`ColorRole`].
    pub fn value_role(mut self, role: ColorRole) -> Self {
        self.value_role = Some(role);
        self
    }
}

impl RenderOnce for MetricTile {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = gpui_material::material_theme(cx);
        let tokens = theme_tokens(cx);
        let value_color = self
            .value_role
            .map_or(tokens.on_surface, |role| role_color(theme, role));

        let mut tile = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(self.label),
            )
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(value_color)
                    .child(self.value),
            );

        if let Some(sublabel) = self.sublabel {
            tile = tile.child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(sublabel),
            );
        }

        tile
    }
}

/// Centered Material 3 empty-state placeholder with heading, description, and optional action.
#[derive(IntoElement)]
pub struct EmptyState {
    heading: SharedString,
    description: SharedString,
    action: Option<AnyElement>,
    bordered: bool,
}

impl EmptyState {
    /// Creates an empty-state placeholder with a heading and explanatory description.
    pub fn new(heading: impl Into<SharedString>, description: impl Into<SharedString>) -> Self {
        Self {
            heading: heading.into(),
            description: description.into(),
            action: None,
            bordered: true,
        }
    }

    /// Renders without its own outer card border/background (use inside bordered tables/cards).
    pub fn borderless(mut self) -> Self {
        self.bordered = false;
        self
    }

    /// Attaches an optional action element (e.g. a button or link) beneath the description.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let mut container = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .when(self.bordered, |this| {
                this.p(px(24.0))
                    .rounded(px(16.0))
                    .bg(tokens.surface_container_lowest)
                    .border_1()
                    .border_color(tokens.outline_variant)
            })
            .when(!self.bordered, |this| {
                this.w_full().py(px(32.0)).px(px(16.0))
            })
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(self.heading),
            );

        if !self.description.is_empty() {
            container = container.child(
                div()
                    .text_sm()
                    .text_color(tokens.on_surface_variant)
                    .child(self.description),
            );
        }

        if let Some(action) = self.action {
            container = container.child(div().pt(px(4.0)).child(action));
        }

        container
    }
}

/// Callback invoked when a [`SwitchRow`] toggles.
type SwitchChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Compact `44px` switch row designed for hairline-divided [`SwitchGroup`] containers.
#[derive(IntoElement)]
pub struct SwitchRow {
    id: ElementId,
    label: SharedString,
    subtitle: Option<SharedString>,
    checked: bool,
    disabled: bool,
    on_change: Option<SwitchChangeHandler>,
}

impl SwitchRow {
    /// Creates a compact toggle row with an accessible switch ID, visible label, and checked state.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            subtitle: None,
            checked,
            disabled: false,
            on_change: None,
        }
    }

    /// Sets an optional compact secondary line below the row label.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        let sub: SharedString = subtitle.into();
        if !sub.is_empty() {
            self.subtitle = Some(sub);
        }
        self
    }

    /// Disables the switch interaction when `true`.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Registers a callback invoked whenever the switch toggles.
    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SwitchRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mut sw = Switch::new(self.id, self.label.clone(), self.checked)
            .show_label(false)
            .disabled(self.disabled);
        if let Some(handler) = self.on_change {
            sw = sw.on_change(move |next, window, cx| handler(next, window, cx));
        }

        let label_color = if self.disabled {
            tokens.on_surface_variant.opacity(0.6)
        } else {
            tokens.on_surface
        };

        let mut text_col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(label_color)
                    .child(self.label),
            );
        if let Some(sub) = self.subtitle {
            text_col = text_col.child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(sub),
            );
        }

        div()
            .w_full()
            .min_h(px(44.0))
            .px(px(14.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(text_col)
            .child(div().flex_none().child(sw))
    }
}

/// Hairline-divided Material 3 list container for grouping related [`SwitchRow`] or setting rows.
#[derive(IntoElement)]
pub struct SwitchGroup {
    rows: Vec<AnyElement>,
}

impl Default for SwitchGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl SwitchGroup {
    /// Creates an empty grouped list container.
    pub fn new() -> Self {
        Self { rows: Vec::new() }
    }

    /// Appends a row to the group.
    pub fn row(mut self, row: impl IntoElement) -> Self {
        self.rows.push(row.into_any_element());
        self
    }
}

impl ParentElement for SwitchGroup {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.rows.extend(elements);
    }
}

impl RenderOnce for SwitchGroup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mut container = div()
            .w_full()
            .rounded(px(12.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .overflow_hidden()
            .flex()
            .flex_col();

        for (index, row) in self.rows.into_iter().enumerate() {
            if index > 0 {
                container = container.child(div().w_full().h(px(1.0)).bg(tokens.outline_variant));
            }
            container = container.child(row);
        }

        container
    }
}

/// Compact horizontal key-value setting row (`label` left, control right) avoiding stacked
/// micro-labels above self-contained segmented controls or badges.
#[derive(IntoElement)]
pub struct InlineFieldRow {
    label: SharedString,
    control: AnyElement,
}

impl InlineFieldRow {
    /// Creates an inline key-value row with `label` on the left and `control` on the right.
    pub fn new(label: impl Into<SharedString>, control: impl IntoElement) -> Self {
        Self {
            label: label.into(),
            control: control.into_any_element(),
        }
    }
}

impl RenderOnce for InlineFieldRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        div()
            .w_full()
            .min_h(px(36.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(self.label),
            )
            .child(div().flex_none().child(self.control))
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
