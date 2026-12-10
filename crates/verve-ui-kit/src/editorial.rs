//! Concept C ("Editorial Sanctuary") Material 3 Expressive UI primitives for Verve.
//!
//! Built on top of real `gpui-material 0.5.2` widgets, spring motion, and shape views,
//! following M3 Expressive tonal hierarchy, segmented containment (`24px` outer / `4px` inner),
//! zero nested `1px` box borders, and zero dim explanatory micro-copy.

use std::cell::RefCell;
use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, Anchor, AnyElement, App, ElementId, Entity, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Pixels, Radians, RenderOnce, Rgba, Role,
    ScrollHandle, SharedString, SpringConfig, SpringState, StatefulInteractiveElement, Styled,
    Window, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt;
use gpui_material::foundation::{animate, current_material_theme, font_cache_revision};
use gpui_material::theme::{
    ColorRole, CornerShape, Density, Elevation, LogicalEdges, MaterialShape, MotionKind,
    MotionSpec, MotionSpeed, TypeRole, Typography,
};
use gpui_material::{
    ButtonColors, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonSegmentStyle,
    ButtonVariant, Collapsible, ContentArrangement, ControlShapes, ControlSize, EmptyView, Icon,
    LinearProgress, LoadingIndicator, MaterialShapeView, MenuItem, MenuSurfaceStyle, ProgressShape,
    SemanticTone, SplitButton, Text, ToggleButton, Toolbar, ToolbarAction, ToolbarColor,
    ToolbarColors, ToolbarOrientation, ToolbarPlacement, ToolbarScrollBehavior, ToolbarScrollState,
    Tooltip,
};

use crate::primitives::segmented_group;
use crate::theme::{KernelHealthState, UiDensity, with_theme_tokens};

static VERVE_LOGO_MARK_SVG: LazyLock<Arc<[u8]>> = LazyLock::new(|| {
    Arc::from(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none"><path d="M4.5 6.5L12 19L19.5 6.5" stroke="#000000" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/><circle cx="12" cy="7.5" r="2.3" fill="#000000"/></svg>"##
            .as_slice(),
    )
});

static SPLIT_CHEVRON_SVG: LazyLock<Arc<[u8]>> = LazyLock::new(|| {
    Arc::from(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none"><path d="M7 10L12 15L17 10" stroke="#000000" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
            .as_slice(),
    )
});

/// Linearly interpolates two [`Hsla`] colors in sRGB space to avoid hue-wheel sweep artifacts
/// when crossfading between neutral surfaces and chromatic M3 tonal containers.
pub fn lerp_hsla(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    let a: Rgba = from.into();
    let b: Rgba = to.into();
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

fn motion_spring_config(spec: MotionSpec) -> Option<SpringConfig> {
    let MotionSpec::Spring(spring) = spec else {
        return None;
    };
    if !spring.stiffness.is_finite()
        || spring.stiffness <= 0.0
        || !spring.damping_ratio.is_finite()
        || spring.damping_ratio < 0.0
    {
        return None;
    }
    let freq = spring.stiffness.sqrt();
    Some(SpringConfig::new(
        spring.stiffness,
        2.0 * spring.damping_ratio * freq,
        1.0,
    ))
}

struct MountSpringChannel {
    state: SpringState,
    target: f32,
    settled: bool,
    updated_at: Option<Instant>,
    tween_from: f32,
    tween_started_at: Option<Instant>,
}

impl MountSpringChannel {
    fn new(initial: f32) -> Self {
        Self {
            state: SpringState {
                position: initial,
                velocity: 0.0,
            },
            target: initial,
            settled: false,
            updated_at: None,
            tween_from: initial,
            tween_started_at: None,
        }
    }

    fn settle(&mut self, value: f32) -> (f32, bool) {
        self.state = SpringState {
            position: value,
            velocity: 0.0,
        };
        self.target = value;
        self.settled = true;
        self.updated_at = None;
        self.tween_started_at = None;
        (value, false)
    }

    fn step(
        &mut self,
        target: f32,
        spec: MotionSpec,
        epsilon: f32,
        now: Instant,
        reduced_motion: bool,
    ) -> (f32, bool) {
        if !target.is_finite() || reduced_motion || matches!(spec, MotionSpec::Instant) {
            return self.settle(if target.is_finite() {
                target
            } else {
                self.state.position
            });
        }

        if self.settled && (self.target - target).abs() <= 1e-5 {
            return (target, false);
        }

        if let Some(cfg) = motion_spring_config(spec) {
            let dt = match self.updated_at {
                Some(prev) => now.saturating_duration_since(prev).as_secs_f32().min(0.05),
                None => 0.0,
            };
            let prev_target = if self.settled { target } else { self.target };
            self.settled = false;
            self.target = target;
            self.updated_at = Some(now);
            let next = if dt > 0.0 {
                cfg.step(self.state, prev_target, dt)
            } else {
                self.state
            };
            if cfg.is_settled(next, target, epsilon) {
                return self.settle(target);
            }
            self.state = next;
            return (next.position, true);
        }

        match spec {
            MotionSpec::Tween { duration_ms, .. } => {
                let duration_secs = f32::from(duration_ms) / 1000.0;
                if duration_secs <= 0.0 {
                    return self.settle(target);
                }
                if (self.target - target).abs() > 1e-5 || self.tween_started_at.is_none() {
                    self.tween_from = self.state.position;
                    self.tween_started_at = Some(now);
                    self.target = target;
                    self.settled = false;
                }
                let elapsed = self.tween_started_at.map_or(0.0, |start| {
                    now.saturating_duration_since(start).as_secs_f32()
                });
                let raw = (elapsed / duration_secs).clamp(0.0, 1.0);
                if raw >= 1.0 {
                    return self.settle(target);
                }
                // Smooth ease-out cubic fallback for tween themes.
                let eased = 1.0 - (1.0 - raw).powi(3);
                let value = self.tween_from + (target - self.tween_from) * eased;
                self.state.position = value;
                (value, true)
            }
            MotionSpec::Instant | MotionSpec::Spring(_) => self.settle(target),
        }
    }
}

/// Samples a keyed spring channel that initializes at `initial` on first mount and springs to
/// `target`, returning `(current_value, still_running)`.
///
/// Snaps immediately under `cx.reduce_motion()` and performs zero state mutations or frame
/// requests once settled (`0fps` idle).
fn animate_from(
    id: impl Into<ElementId>,
    initial: f32,
    target: f32,
    spec: MotionSpec,
    epsilon: f32,
    window: &mut Window,
    cx: &mut App,
) -> (f32, bool) {
    let reduced = cx.reduce_motion();
    if reduced || matches!(spec, MotionSpec::Instant) || !target.is_finite() {
        return (if target.is_finite() { target } else { initial }, false);
    }
    let state = window.use_keyed_state((id.into(), "__verve-mount-spring"), cx, |_, _| {
        MountSpringChannel::new(initial)
    });
    let window_visible = window.is_visible();
    {
        let current = state.read(cx);
        if current.settled && (current.target - target).abs() <= 1e-5 {
            return (target, false);
        }
        if !window_visible {
            return (current.state.position, false);
        }
    }
    let now = cx.background_executor().now();
    let (value, running) = state.update(cx, |channel, _| {
        channel.step(target, spec, epsilon, now, reduced)
    });
    if running && window_visible {
        window.request_animation_frame();
    }
    (value, running)
}

fn is_activate_key(ev: &KeyDownEvent) -> bool {
    !ev.keystroke.modifiers.modified() && matches!(ev.keystroke.key.as_str(), "enter" | "space")
}

// ============================================================================
// VerveLogoMark (Concept C Rounded-Square Primary Container V + Apex Dot Emblem)
// ============================================================================

/// Concept C Editorial Sanctuary brand emblem: a rounded-square `primary_container` vessel
/// (`radius = size * 0.34`, default `32px`) housing a crisp rounded-cap geometric **V** stroke
/// with centered apex dot rendered in `on_primary_container`.
///
/// Always stays calm and brand-true regardless of kernel or service runtime state.
#[derive(IntoElement)]
pub struct VerveLogoMark {
    id: Option<ElementId>,
    size: Pixels,
}

impl Default for VerveLogoMark {
    fn default() -> Self {
        Self::new()
    }
}

impl VerveLogoMark {
    /// Creates a `32px` Concept C brand logo mark.
    pub const fn new() -> Self {
        Self {
            id: None,
            size: px(32.0),
        }
    }

    /// Assigns a stable [`ElementId`] for test observability.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the logo mark square side length in logical pixels (defaults to `32px`).
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }
}

impl RenderOnce for VerveLogoMark {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (primary_container, on_primary_container) = with_theme_tokens(cx, |tokens| {
            (tokens.primary_container, tokens.on_primary_container)
        });
        let side = f32::from(self.size).max(16.0);
        let radius = px((side * 0.34).round());
        let glyph_size = px(side * (18.0 / 32.0));

        let mark = div()
            .size(px(side))
            .rounded(radius)
            .flex_none()
            .bg(primary_container)
            .text_color(on_primary_container)
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::svg_data(Arc::clone(&VERVE_LOGO_MARK_SVG))
                    .size(glyph_size)
                    .color_override(on_primary_container),
            );

        if let Some(id) = self.id {
            let mark = mark.id(id);
            #[cfg(any(test, feature = "test-support"))]
            return mark.test_support().into_any_element();
            #[cfg(not(any(test, feature = "test-support")))]
            return mark.into_any_element();
        }
        mark.into_any_element()
    }
}

// ============================================================================
// EditorialSplitButton (M3 Split Pill + Spring Chevron + Rounded Menu)
// ============================================================================

/// Calm Material 3 Expressive split button matching Concept C, backed by native
/// [`gpui_material::SplitButton`]:
/// - Leading tonal pill (`secondary_container` / `on_secondary_container`) with `2px` gap
/// - Trailing chevron trigger that transitions to `primary` / `on_primary` and spring-rotates its
///   chevron `180°` (`Fast Spatial`) when its rounded elevated [`gpui_material::Menu`]
///   (`editorial_menu_style()`) opens
/// - Optional plain [`Tooltip`] automatically suppressed via `TooltipSuppressionScope` while the
///   dropdown menu is open.
#[derive(IntoElement)]
pub struct EditorialSplitButton {
    id: ElementId,
    label: SharedString,
    menu_label: SharedString,
    tooltip: Option<SharedString>,
    leading_content: Option<AnyElement>,
    menu_items: Vec<MenuItem>,
    height: Pixels,
    disabled: bool,
    menu_disabled: bool,
    menu_anchor: Anchor,
    on_activate: Option<RowClickHandler>,
}

impl EditorialSplitButton {
    /// Creates an [`EditorialSplitButton`] with a primary `label`, trailing `menu_label`,
    /// and dropdown [`MenuItem`] actions.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        menu_label: impl Into<SharedString>,
        menu_items: impl IntoIterator<Item = MenuItem>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            menu_label: menu_label.into(),
            tooltip: None,
            leading_content: None,
            menu_items: menu_items.into_iter().collect(),
            height: px(36.0),
            disabled: false,
            menu_disabled: false,
            menu_anchor: Anchor::TopRight,
            on_activate: None,
        }
    }

    /// Attaches a plain tooltip scoped strictly to the leading primary segment and automatically
    /// suppressed while the trailing dropdown menu is open so it never collides over menu items.
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Replaces the leading label presentation while keeping `label` as the accessible button name.
    pub fn leading_content(mut self, content: impl IntoElement) -> Self {
        self.leading_content = Some(content.into_any_element());
        self
    }

    /// Overrides the split button height (defaults to `36px`).
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    /// Disables the leading primary action when `true`.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Disables the trailing menu trigger when `true`.
    pub fn menu_disabled(mut self, disabled: bool) -> Self {
        self.menu_disabled = disabled;
        self
    }

    /// Sets the popup [`Anchor`] alignment for the dropdown menu (defaults to [`Anchor::TopRight`]).
    pub fn menu_anchor(mut self, anchor: Anchor) -> Self {
        self.menu_anchor = anchor;
        self
    }

    /// Registers a callback invoked when the leading primary segment is clicked.
    pub fn on_activate(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_activate = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for EditorialSplitButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (primary, on_primary) =
            with_theme_tokens(cx, |tokens| (tokens.primary, tokens.on_primary));
        let trailing_style = ButtonSegmentStyle {
            colors: ButtonColors {
                checked_container: Some(primary),
                checked_content: Some(on_primary),
                ..Default::default()
            },
            ..Default::default()
        };

        let mut split = SplitButton::new(
            self.id.clone(),
            self.label,
            self.menu_label,
            self.menu_items,
        )
        .variant(ButtonVariant::FilledTonal)
        .size(ControlSize::Small)
        .height(px(f32::from(self.height).max(28.0)))
        .menu_anchor(self.menu_anchor)
        .menu_appearance(editorial_menu_style())
        .trailing_style(trailing_style)
        .disabled(self.disabled)
        .menu_disabled(self.menu_disabled);

        if let Some(content) = self.leading_content {
            split = split.leading_content(content);
        }
        if let Some(handler) = self.on_activate {
            split = split.on_activate(move |window, cx| handler(window, cx));
        }

        let element = match self.tooltip {
            Some(tip) => {
                Tooltip::plain((self.id.clone(), "tooltip"), split, tip).into_any_element()
            }
            None => split.into_any_element(),
        };

        #[cfg(any(test, feature = "test-support"))]
        return div()
            .id(self.id)
            .flex_none()
            .test_support()
            .child(element)
            .into_any_element();

        #[cfg(not(any(test, feature = "test-support")))]
        element
    }
}

// ============================================================================
// PageCanvas & EditorialHeader
// ============================================================================

/// Centered generous-margin editorial layout container (`max-width: 840px` or `940px` wide)
/// with bottom breathing clearance for [`FloatingActionDock`].
#[derive(IntoElement)]
pub struct PageCanvas {
    max_width: Pixels,
    gap: Pixels,
    padding_top: Pixels,
    bottom_clearance: Pixels,
    children: Vec<AnyElement>,
}

impl Default for PageCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl PageCanvas {
    /// Creates a standard Editorial Sanctuary canvas (`max-width: 840px`, `24px` vertical rhythm,
    /// `12px` top padding, `108px` bottom clearance for a floating action dock).
    pub fn new() -> Self {
        Self {
            max_width: px(840.0),
            gap: px(24.0),
            padding_top: px(12.0),
            bottom_clearance: px(108.0),
            children: Vec::new(),
        }
    }

    /// Switches to the wider editorial column (`940px`) suited for node lists and data streams.
    pub fn wide(mut self) -> Self {
        self.max_width = px(940.0);
        self
    }

    /// Overrides the maximum column width.
    pub fn max_width(mut self, max_width: Pixels) -> Self {
        self.max_width = max_width;
        self
    }

    /// Overrides vertical spacing between top-level editorial sections (defaults to `24px`).
    pub fn gap(mut self, gap: Pixels) -> Self {
        self.gap = gap;
        self
    }

    /// Overrides top padding inside the editorial canvas (defaults to `12px`).
    pub fn padding_top(mut self, padding_top: Pixels) -> Self {
        self.padding_top = padding_top;
        self
    }

    /// Overrides bottom clearance padding (defaults to `108px` to clear [`FloatingActionDock`]).
    pub fn bottom_clearance(mut self, clearance: Pixels) -> Self {
        self.bottom_clearance = clearance;
        self
    }
}

impl ParentElement for PageCanvas {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for PageCanvas {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let step =
            UiDensity::from_material_density(current_material_theme(window, cx).layout.density)
                .spacing_step();
        let pad_x = px(28.0 + step * 6.0);
        let pad_top = (self.padding_top + px(step * 4.0)).max(px(4.0));
        let gap = (self.gap + px(step * 6.0)).max(px(10.0));
        div()
            .w_full()
            .max_w(self.max_width)
            .mx_auto()
            .px(pad_x)
            .pt(pad_top)
            .pb(self.bottom_clearance)
            .flex()
            .flex_col()
            .gap(gap)
            .children(self.children)
    }
}

/// Editorial section or page header rendered with emphasized Material 3 typography and
/// zero light-gray explanatory subtitle slots.
#[derive(IntoElement)]
pub struct EditorialHeader {
    title: SharedString,
    role: TypeRole,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
}

impl EditorialHeader {
    /// Creates an editorial header styled with emphasized [`TypeRole::HeadlineSmall`].
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            role: TypeRole::HeadlineSmall,
            leading: None,
            trailing: None,
        }
    }

    /// Uses a section-level [`TypeRole::TitleMedium`] scale instead of page-level [`TypeRole::HeadlineSmall`].
    pub fn section(mut self) -> Self {
        self.role = TypeRole::TitleMedium;
        self
    }

    /// Overrides the Material typography [`TypeRole`].
    pub fn role(mut self, role: TypeRole) -> Self {
        self.role = role;
        self
    }

    /// Attaches an optional leading badge or icon before the title.
    pub fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// Attaches an optional trailing action or status pill aligned to the right edge.
    pub fn trailing(mut self, trailing: impl IntoElement) -> Self {
        self.trailing = Some(trailing.into_any_element());
        self
    }
}

impl RenderOnce for EditorialHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut left = div()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0));
        if let Some(leading) = self.leading {
            left = left.child(leading);
        }
        left = left.child(
            Text::new(self.title)
                .role(self.role)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        );

        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(left);
        if let Some(trailing) = self.trailing {
            row = row.child(div().flex_none().child(trailing));
        }
        row
    }
}

// ============================================================================
// M3 Expressive Segmented Containment (SegmentedGroup / SegmentedRow)
// ============================================================================

/// Logical position of a [`SegmentedRow`] inside a [`SegmentedGroup`], controlling outer `24px`
/// vs. inner touching `4px` corner radii.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SegmentedPosition {
    /// First row of a multi-row group (`24px` top corners, `4px` bottom corners).
    First,
    /// Interior row of a multi-row group (`4px` all corners).
    #[default]
    Middle,
    /// Final row of a multi-row group (`4px` top corners, `24px` bottom corners).
    Last,
    /// Standalone single row (`24px` all corners).
    Only,
}

impl SegmentedPosition {
    /// Computes the position for `index` within a group of `total` rows.
    pub const fn for_index(index: usize, total: usize) -> Self {
        if total <= 1 {
            Self::Only
        } else if index == 0 {
            Self::First
        } else if index + 1 >= total {
            Self::Last
        } else {
            Self::Middle
        }
    }
}

type RowClickHandler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Single tonal row in a Material 3 Expressive segmented containment list.
///
/// Renders on `surface_container_low` with `24px` outer corners and `4px` inner touching corners,
/// zero harsh `1px` gray box borders, tonal hover/selected/expanded shape morphing, and zero
/// explanatory subtitle slots.
#[derive(IntoElement)]
pub struct SegmentedRow {
    id: Option<ElementId>,
    aria_label: Option<SharedString>,
    position: SegmentedPosition,
    selected: bool,
    expanded: bool,
    clickable: bool,
    padding_x: Pixels,
    padding_y: Pixels,
    on_click: Option<RowClickHandler>,
    children: Vec<AnyElement>,
}

impl Default for SegmentedRow {
    fn default() -> Self {
        Self::new()
    }
}

impl SegmentedRow {
    /// Creates an empty segmented row with generous Editorial Sanctuary padding (`20px × 15px`).
    pub fn new() -> Self {
        Self {
            id: None,
            aria_label: None,
            position: SegmentedPosition::Only,
            selected: false,
            expanded: false,
            clickable: false,
            padding_x: px(20.0),
            padding_y: px(15.0),
            on_click: None,
            children: Vec::new(),
        }
    }

    /// Assigns a stable [`ElementId`] (enabling hover state, click handling, and test-support queries).
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Assigns an accessible label when this row is interactive.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Overrides the row's [`SegmentedPosition`] (automatically assigned by [`SegmentedGroup`]).
    pub fn position(mut self, position: SegmentedPosition) -> Self {
        self.position = position;
        self
    }

    /// Applies Material 3 selected tonal fill (`primary_container`) and `18px` corner morph.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Applies expanded disclosure tonal fill (`surface_container`) and `22px` corner morph.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    /// Enables interactive hover tonal shift and pointer cursor even when child controls own clicks.
    pub fn clickable(mut self, clickable: bool) -> Self {
        self.clickable = clickable;
        self
    }

    /// Overrides horizontal padding (defaults to `20px`).
    pub fn padding_x(mut self, padding_x: Pixels) -> Self {
        self.padding_x = padding_x;
        self
    }

    /// Overrides vertical padding (defaults to `15px`).
    pub fn padding_y(mut self, padding_y: Pixels) -> Self {
        self.padding_y = padding_y;
        self
    }

    /// Registers a click callback for the entire row (automatically marks the row clickable).
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.clickable = true;
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl ParentElement for SegmentedRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SegmentedRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (
            surface_container_low,
            surface_container,
            primary_container,
            on_surface,
            on_primary_container,
        ) = with_theme_tokens(cx, |tokens| {
            (
                tokens.surface_container_low,
                tokens.surface_container,
                tokens.primary_container,
                tokens.on_surface,
                tokens.on_primary_container,
            )
        });
        let (target_top_r, target_bottom_r) = if self.selected {
            (18.0_f32, 18.0_f32)
        } else if self.expanded {
            (22.0_f32, 22.0_f32)
        } else {
            match self.position {
                SegmentedPosition::First => (24.0_f32, 4.0_f32),
                SegmentedPosition::Middle => (4.0_f32, 4.0_f32),
                SegmentedPosition::Last => (4.0_f32, 24.0_f32),
                SegmentedPosition::Only => (24.0_f32, 24.0_f32),
            }
        };

        let reduced = cx.reduce_motion();
        let (top_r, bottom_r, bg, fg) = if !reduced && let Some(id) = self.id.as_ref() {
            let theme = current_material_theme(window, cx);
            let radius_motion = theme
                .motion
                .spec(MotionKind::Spatial, MotionSpeed::Fast, false);
            let tone_motion = theme
                .motion
                .spec(MotionKind::Effects, MotionSpeed::Fast, false);

            // Preserve subtle M3 Expressive elastic spring overshoot within [4px, 26px].
            let top_r = animate(
                (id.clone(), "seg-top-r"),
                target_top_r,
                radius_motion,
                window,
                cx,
            )
            .clamp(4.0, 26.0);
            let bottom_r = animate(
                (id.clone(), "seg-bot-r"),
                target_bottom_r,
                radius_motion,
                window,
                cx,
            )
            .clamp(4.0, 26.0);

            let exp_t = animate(
                (id.clone(), "seg-exp-t"),
                if self.expanded && !self.selected {
                    1.0
                } else {
                    0.0
                },
                tone_motion,
                window,
                cx,
            )
            .clamp(0.0, 1.0);
            let sel_t = animate(
                (id.clone(), "seg-sel-t"),
                if self.selected { 1.0 } else { 0.0 },
                tone_motion,
                window,
                cx,
            )
            .clamp(0.0, 1.0);

            let resting_bg = lerp_hsla(surface_container_low, surface_container, exp_t);
            let bg = lerp_hsla(resting_bg, primary_container, sel_t);
            let fg = lerp_hsla(on_surface, on_primary_container, sel_t);
            (px(top_r), px(bottom_r), bg, fg)
        } else {
            let (bg, fg) = if self.selected {
                (primary_container, on_primary_container)
            } else if self.expanded {
                (surface_container, on_surface)
            } else {
                (surface_container_low, on_surface)
            };
            (px(target_top_r), px(target_bottom_r), bg, fg)
        };

        let step =
            UiDensity::from_material_density(current_material_theme(window, cx).layout.density)
                .spacing_step();
        let pad_x = (self.padding_x + px(step * 4.0)).max(px(12.0));
        let pad_y = (self.padding_y + px(step * 4.0)).max(px(8.0));

        let base = div()
            .w_full()
            .px(pad_x)
            .py(pad_y)
            .bg(bg)
            .text_color(fg)
            .rounded_tl(top_r)
            .rounded_tr(top_r)
            .rounded_bl(bottom_r)
            .rounded_br(bottom_r)
            .flex()
            .flex_col()
            .children(self.children);

        if let Some(id) = self.id {
            let clickable = self.clickable || self.on_click.is_some();
            let hover_bg = if self.selected {
                primary_container.blend(on_primary_container.opacity(0.06))
            } else {
                surface_container
            };
            let row_focus = self.on_click.is_some().then(|| {
                window
                    .use_keyed_state((id.clone(), "seg-focus"), cx, |_, cx| cx.focus_handle())
                    .read(cx)
                    .clone()
            });
            let row = base
                .id(id)
                .when_some(self.aria_label, |el, label| el.aria_label(label))
                .when(self.selected, |el| el.aria_selected(true))
                .when_some(row_focus.clone(), |el, focus| {
                    el.role(Role::Button).track_focus(&focus)
                })
                .when(clickable, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).rounded(px(18.0)))
                        .active(|a| a.rounded(px(16.0)))
                })
                .when_some(self.on_click, |el, handler| {
                    let handler_key = Rc::clone(&handler);
                    let handler_a11y = Rc::clone(&handler);
                    let focus_a11y = row_focus.clone();
                    el.on_click(move |_, window, cx| handler(window, cx))
                        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if is_activate_key(ev) {
                                handler_key(window, cx);
                                cx.stop_propagation();
                            }
                        })
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            if let Some(focus) = focus_a11y.as_ref() {
                                focus.focus(window, cx);
                            }
                            handler_a11y(window, cx);
                        })
                });

            #[cfg(any(test, feature = "test-support"))]
            return row.test_support().into_any_element();

            #[cfg(not(any(test, feature = "test-support")))]
            row.into_any_element()
        } else {
            base.into_any_element()
        }
    }
}

/// Vertical Material 3 Expressive segmented containment stack (`gap: 3px`, outer `24px` / inner `4px`,
/// zero `1px` outer border cage).
#[derive(IntoElement)]
pub struct SegmentedGroup {
    rows: Vec<SegmentedRow>,
    gap: Pixels,
}

impl Default for SegmentedGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl SegmentedGroup {
    /// Creates an empty [`SegmentedGroup`].
    pub fn new() -> Self {
        Self {
            rows: Vec::new(),
            gap: px(3.0),
        }
    }

    /// Appends one [`SegmentedRow`]; corner positions are automatically resolved at render time.
    pub fn row(mut self, row: SegmentedRow) -> Self {
        self.rows.push(row);
        self
    }

    /// Appends an iterator of [`SegmentedRow`] items.
    pub fn rows(mut self, rows: impl IntoIterator<Item = SegmentedRow>) -> Self {
        self.rows.extend(rows);
        self
    }

    /// Overrides the vertical separation between rows (defaults to `3px`).
    pub fn gap(mut self, gap: Pixels) -> Self {
        self.gap = gap;
        self
    }
}

impl RenderOnce for SegmentedGroup {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let total = self.rows.len();
        let positioned = self
            .rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| row.position(SegmentedPosition::for_index(index, total)));

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(self.gap)
            .children(positioned)
    }
}

// ============================================================================
// HeroTogglePill (Sculptural Oversized Pill Toggle with Spring Corner Morph)
// ============================================================================

/// Active tonal palette for [`HeroTogglePill`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HeroToggleTone {
    /// Primary tonal container (`primary_container` / `on_primary_container` + `primary` badge).
    #[default]
    Primary,
    /// Tertiary tonal container (`tertiary_container` / `on_tertiary_container` + `tertiary` badge).
    Tertiary,
}

type HeroToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App) + 'static>;

/// Sculptural `58px`-tall oversized Material 3 Expressive toggle pill backed directly by
/// [`gpui_material::ToggleButton`] (`.full_width(true)`, `.height(px(58.0))`,
/// `.trailing_content(...)`), spring-morphing between full pill (`Full`) when inactive and
/// rounded-rectangle (`16px` radius) when active, pairing a bold label + icon on the left
/// with a crisp tonal status pill on the right.
#[derive(IntoElement)]
pub struct HeroTogglePill {
    id: ElementId,
    label: SharedString,
    status_label: Option<SharedString>,
    icon: Option<AnyElement>,
    checked: bool,
    disabled: bool,
    tone: HeroToggleTone,
    on_change: Option<HeroToggleHandler>,
}

impl HeroTogglePill {
    /// Creates a sculptural oversized toggle pill.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            status_label: None,
            icon: None,
            checked,
            disabled: false,
            tone: HeroToggleTone::Primary,
            on_change: None,
        }
    }

    /// Sets the crisp trailing status pill text (e.g. `"Active"`, `"Mixed"`, `"Off"`).
    pub fn status_label(mut self, status: impl Into<SharedString>) -> Self {
        self.status_label = Some(status.into());
        self
    }

    /// Sets the leading icon (callers should pass a filled symbol when active, outlined when inactive).
    pub fn icon(mut self, icon: impl IntoElement) -> Self {
        self.icon = Some(icon.into_any_element());
        self
    }

    /// Chooses the active tonal container palette ([`HeroToggleTone::Primary`] or [`HeroToggleTone::Tertiary`]).
    pub fn tone(mut self, tone: HeroToggleTone) -> Self {
        self.tone = tone;
        self
    }

    /// Disables user interaction and dims the control when `true`.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Registers a callback invoked with the requested next checked state on click.
    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for HeroTogglePill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = self.tone;
        let (
            surface_container_low,
            surface_container_high,
            on_surface,
            on_surface_variant,
            active_bg,
            active_fg,
            active_badge_bg,
            active_badge_fg,
        ) = with_theme_tokens(cx, |tokens| {
            let (a_bg, a_fg, ab_bg, ab_fg) = match tone {
                HeroToggleTone::Primary => (
                    tokens.primary_container,
                    tokens.on_primary_container,
                    tokens.primary,
                    tokens.on_primary,
                ),
                HeroToggleTone::Tertiary => (
                    tokens.tertiary_container,
                    tokens.on_tertiary_container,
                    tokens.tertiary,
                    tokens.on_tertiary,
                ),
            };
            (
                tokens.surface_container_low,
                tokens.surface_container_high,
                tokens.on_surface,
                tokens.on_surface_variant,
                a_bg,
                a_fg,
                ab_bg,
                ab_fg,
            )
        });

        let status_badge = self.status_label.map(|status| {
            let color_t = if cx.reduce_motion() {
                if self.checked { 1.0 } else { 0.0 }
            } else {
                let theme = current_material_theme(window, cx);
                let color_motion =
                    theme
                        .motion
                        .spec(MotionKind::Effects, MotionSpeed::Default, false);
                animate(
                    (self.id.clone(), "hero-toggle-badge-color"),
                    if self.checked { 1.0 } else { 0.0 },
                    color_motion,
                    window,
                    cx,
                )
                .clamp(0.0, 1.0)
            };
            let badge_bg = lerp_hsla(surface_container_low, active_badge_bg, color_t);
            let badge_fg = lerp_hsla(on_surface_variant, active_badge_fg, color_t);

            div()
                .flex_none()
                .px(px(12.0))
                .py(px(4.0))
                .rounded_full()
                .bg(badge_bg)
                .child(
                    Text::label_medium(status)
                        .emphasized(true)
                        .color_override(badge_fg),
                )
        });

        let step =
            UiDensity::from_material_density(current_material_theme(window, cx).layout.density)
                .spacing_step();
        let mut toggle = ToggleButton::tonal(self.id, self.label, self.checked)
            .size(ControlSize::Medium)
            .full_width(true)
            .height(px(58.0 + step * 8.0))
            .content_padding(LogicalEdges::symmetric(20.0 + step * 4.0, 4.0))
            .disabled(self.disabled)
            .shapes(ControlShapes {
                resting: Some(CornerShape::Full),
                pressed: Some(CornerShape::uniform(14.0)),
                checked: Some(CornerShape::uniform(16.0)),
            })
            .colors(ButtonColors {
                container: Some(surface_container_high),
                content: Some(on_surface),
                checked_container: Some(active_bg),
                checked_content: Some(active_fg),
                ..Default::default()
            });

        if let Some(icon) = self.icon {
            toggle = toggle.leading_icon(icon);
        }
        if let Some(badge) = status_badge {
            toggle = toggle.trailing_content(badge);
        }
        if let Some(cb) = self.on_change {
            toggle = toggle.on_change(move |next_state, window, cx| {
                cb(next_state, window, cx);
            });
        }

        div().flex_1().min_w(px(200.0)).child(toggle)
    }
}

/// Returns Concept C's Material 3 Expressive rounded elevated [`MenuSurfaceStyle`]
/// (`20px` corners, `Level3` shadow elevation, `SurfaceContainerHigh` tonal fill)
/// for standalone [`gpui_material::Menu`] popups.
pub fn editorial_menu_style() -> MenuSurfaceStyle {
    MenuSurfaceStyle {
        shape: Some(CornerShape::uniform(20.0)),
        container: Some(ColorRole::SurfaceContainerHigh),
        shadow_elevation: Some(Elevation::Level3),
        padding: Some(LogicalEdges::symmetric(6.0, 6.0)),
        ..Default::default()
    }
}

// ============================================================================
// ModeButtonGroup (Real gpui_material::ButtonGroup Connected Wrapper)
// ============================================================================

type OptionIconFactory = Rc<dyn Fn() -> AnyElement>;
type ModeSelectHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App) + 'static>;

/// Single option in a [`ModeButtonGroup`].
pub struct ModeOption {
    /// Stable option key emitted when selected.
    pub id: SharedString,
    /// Localized visible label.
    pub label: SharedString,
    /// Disables this option when `true`.
    pub disabled: bool,
    icon: Option<OptionIconFactory>,
}

impl ModeOption {
    /// Creates a new [`ModeOption`] with stable `id` and display `label`.
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            icon: None,
        }
    }

    /// Attaches a repeatable leading icon factory rendered before the label.
    pub fn icon<E: IntoElement>(mut self, factory: impl Fn() -> E + 'static) -> Self {
        self.icon = Some(Rc::new(move || factory().into_any_element()));
        self
    }

    /// Marks this option disabled when `true`.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Real `gpui_material::ButtonGroup::connected` wrapper nested in a shrink-wrapped tonal pill track,
/// ideal for `Rule / Global / Direct` routing modes and `Connections / Rules / Logs` view switchers.
#[derive(IntoElement)]
pub struct ModeButtonGroup {
    id: ElementId,
    aria_label: SharedString,
    options: Vec<ModeOption>,
    selected: SharedString,
    size: ControlSize,
    track: bool,
    track_color: Option<Hsla>,
    on_change: Option<ModeSelectHandler>,
}

impl ModeButtonGroup {
    /// Creates a single-required connected [`ModeButtonGroup`].
    pub fn new(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        options: impl IntoIterator<Item = ModeOption>,
    ) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            options: options.into_iter().collect(),
            selected: SharedString::default(),
            size: ControlSize::Small,
            track: true,
            track_color: None,
            on_change: None,
        }
    }

    /// Marks the option matching `selected_id` as active.
    pub fn selected(mut self, selected_id: impl Into<SharedString>) -> Self {
        self.selected = selected_id.into();
        self
    }

    /// Sets the Material [`ControlSize`] tier (defaults to [`ControlSize::Small`]).
    pub fn size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Controls whether the connected group is wrapped in an outer tonal pill track
    /// (defaults to `true`; set to `false` inside [`FloatingActionDock`] to avoid pill-in-pill nesting).
    pub fn track(mut self, track: bool) -> Self {
        self.track = track;
        self
    }

    /// Overrides the outer tonal pill track color (defaults to `surface_container_high` when `None`).
    pub fn track_color(mut self, color: Option<Hsla>) -> Self {
        self.track_color = color;
        self
    }

    /// Invoked with the newly selected option `id` when the user chooses a segment.
    pub fn on_change(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

/// Connected `ButtonGroup` default horizontal gap (`2px` in `gpui-material 0.5.2`).
const CONNECTED_GROUP_GAP_PX: f32 = 2.0;

/// Extra horizontal headroom added around a shrink-wrapped `ButtonGroup` so physical-pixel
/// rounding at fractional DPI scales (`125%`, `150%`, `175%`) never leaves `bounds.size.width`
/// a subpixel narrower than `ButtonGroup`'s strict `required <= available` overflow check.
const MODE_GROUP_SUBPIXEL_SLACK_PX: f32 = 2.0;

struct ModeGroupWidthCache {
    size: ControlSize,
    density: Density,
    rem_size: Pixels,
    font_revision: u64,
    typography: Typography,
    items: Vec<(SharedString, bool)>,
    slot_width: Pixels,
}

fn mode_group_slot_width(
    id: &ElementId,
    size: ControlSize,
    options: &[ModeOption],
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    if options.is_empty() {
        return px(0.0);
    }

    let theme = current_material_theme(window, cx);
    let density = theme.layout.density;
    let rem_size = window.rem_size();
    let font_revision = font_cache_revision(cx);
    let state = window.use_keyed_state((id.clone(), "mode-group-width-cache"), cx, |_, _| {
        RefCell::<Option<ModeGroupWidthCache>>::new(None)
    });

    let mut slot = state.read(cx).borrow_mut();
    let cache_valid = slot.as_ref().is_some_and(|cached| {
        cached.size == size
            && cached.density == density
            && cached.rem_size == rem_size
            && cached.font_revision == font_revision
            && cached.typography == theme.typography
            && cached.items.len() == options.len()
            && cached
                .items
                .iter()
                .zip(options)
                .all(|((label, has_icon), opt)| {
                    *label == opt.label && *has_icon == opt.icon.is_some()
                })
    });
    if cache_valid {
        return slot.as_ref().map_or(px(0.0), |cached| cached.slot_width);
    }

    let minimum = px(density.interactive_size(1.0));
    let sum: Pixels = options
        .iter()
        .map(|opt| {
            gpui_material::button_composition::group_label_width(
                size,
                opt.label.clone(),
                None,
                opt.icon.is_some(),
                window,
                cx,
            )
            .max(minimum)
        })
        .sum();
    let required = sum + px(CONNECTED_GROUP_GAP_PX) * (options.len().saturating_sub(1) as f32);
    let slot_width = px(f32::from(required).ceil() + MODE_GROUP_SUBPIXEL_SLACK_PX);

    *slot = Some(ModeGroupWidthCache {
        size,
        density,
        rem_size,
        font_revision,
        typography: theme.typography.clone(),
        items: options
            .iter()
            .map(|opt| (opt.label.clone(), opt.icon.is_some()))
            .collect(),
        slot_width,
    });
    slot_width
}

impl RenderOnce for ModeButtonGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let slot_width = mode_group_slot_width(&self.id, self.size, &self.options, window, cx);
        let items = self.options.into_iter().map(|opt| {
            let mut item = ButtonGroupItem::new(opt.id, opt.label).disabled(opt.disabled);
            if let Some(factory) = opt.icon {
                item = item.leading_icon(move || factory());
            }
            item
        });

        let mut group = ButtonGroup::connected(self.id, self.aria_label, items)
            .size(self.size)
            .alignment(ContentArrangement::Center)
            .selection(ButtonGroupSelection::SingleRequired, [self.selected]);

        if let Some(handler) = self.on_change {
            group = group.on_change(move |selection, window, cx| {
                if let Some(first) = selection.into_iter().next() {
                    handler(first, window, cx);
                }
            });
        }

        let track_bg =
            if self.track {
                Some(self.track_color.unwrap_or_else(|| {
                    with_theme_tokens(cx, |tokens| tokens.surface_container_high)
                }))
            } else {
                None
            };
        div()
            .flex_none()
            .max_w_full()
            .when_some(track_bg, |el, bg| {
                el.py(px(4.0)).px(px(3.0)).rounded_full().bg(bg)
            })
            .child(segmented_group(group).w(slot_width).max_w_full())
    }
}

// ============================================================================
// WavyQuotaBar (Real gpui_material::LinearProgress with ProgressShape::Wavy)
// ============================================================================

/// Material 3 Expressive wavy linear progress bar wrapping [`gpui_material::LinearProgress`]
/// with [`ProgressShape::Wavy`] for subscription traffic quotas, syncs, and downloads.
#[derive(IntoElement)]
pub struct WavyQuotaBar {
    id: ElementId,
    aria_label: SharedString,
    value: Option<f32>,
    tone: SemanticTone,
    wavelength: Pixels,
    wave_speed: Option<Pixels>,
    animate_wave: bool,
}

impl WavyQuotaBar {
    /// Creates an indeterminate wavy progress bar.
    pub fn new(id: impl Into<ElementId>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            value: None,
            tone: SemanticTone::Default,
            wavelength: px(28.0),
            wave_speed: None,
            animate_wave: false,
        }
    }

    /// Switches to determinate mode with progress fraction in `0.0..=1.0`.
    ///
    /// Determinate bars default to a static wavy crest (`0fps`, zero idle repaints) unless
    /// [`Self::animate_wave`] or [`Self::wave_speed`] is explicitly enabled.
    pub fn value(mut self, value: f32) -> Self {
        self.value = Some(if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        });
        self
    }

    /// Applies a Material 3 [`SemanticTone`] (e.g., `Warning` near quota limit, `Danger` when exceeded).
    pub fn tone(mut self, tone: SemanticTone) -> Self {
        self.tone = tone;
        self
    }

    /// Sets the wave crest spacing in logical pixels (defaults to `28px`).
    pub fn wavelength(mut self, wavelength: Pixels) -> Self {
        self.wavelength = wavelength;
        self
    }

    /// Opts determinate wavy bars into gentle continuous wave travel (`12px/s` when
    /// [`Self::wave_speed`] is not explicitly set).
    ///
    /// Defaults to `false` so inactive items remain static at `0fps`. `gpui-material`
    /// automatically pauses wave motion when the window is inactive/hidden or
    /// `cx.reduce_motion()` is enabled.
    pub fn animate_wave(mut self, animate: bool) -> Self {
        self.animate_wave = animate;
        self
    }

    /// Explicitly overrides the wave travel speed in logical pixels per second.
    ///
    /// Defaults to static (`0fps`) when determinate ([`Self::value`] set and [`Self::animate_wave`]
    /// is `false`), `12px/s` when determinate with [`Self::animate_wave`] enabled, and `18px/s`
    /// when indeterminate.
    pub fn wave_speed(mut self, speed: Pixels) -> Self {
        self.wave_speed = Some(speed);
        self
    }
}

impl RenderOnce for WavyQuotaBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let allow_wave_motion =
            !cx.reduce_motion() && window.is_visible() && window.is_window_active();
        let mut progress = LinearProgress::new(self.id, self.aria_label)
            .shape(ProgressShape::Wavy)
            .tone(self.tone)
            .wavelength(self.wavelength)
            .wave_amplitude_by(|p| if p > 0.03 && p < 0.98 { 1.0 } else { 0.0 });
        if let Some(speed) = self.wave_speed {
            progress = progress.wave_speed(speed);
            if !allow_wave_motion {
                progress = progress.animate_determinate_wave(false);
            }
        } else if self.animate_wave && allow_wave_motion {
            progress = progress.wave_speed(px(12.0)).animate_determinate_wave(true);
        } else {
            // Native determinate wavy progress stays static (0fps) at rest while
            // indeterminate mode travels smoothly at 18px/s.
            progress = progress
                .wave_speed(px(18.0))
                .animate_determinate_wave(false);
        }
        if let Some(value) = self.value {
            progress = progress.value(value);
        }
        progress
    }
}

// ============================================================================
// MorphLoader (M3 Expressive 7-Shape Polygon Morphing Loader)
// ============================================================================

/// Material 3 Expressive 7-shape polygon morphing loader (`SoftBurst -> Cookie9Sided -> Pentagon
/// -> Pill -> Sunny -> Cookie4Sided -> Oval`), backed directly by
/// [`gpui_material::LoadingIndicator`] with custom `.size(Pixels)` scaling.
#[derive(IntoElement)]
pub struct MorphLoader {
    id: ElementId,
    aria_label: SharedString,
    size: Pixels,
    contained: bool,
    color: Option<Hsla>,
}

impl MorphLoader {
    /// Creates an indeterminate 7-shape morphing loader (defaults to `24px` compact inline size).
    pub fn new(id: impl Into<ElementId>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            size: px(24.0),
            contained: false,
            color: None,
        }
    }

    /// Sets the loader diameter in logical pixels (use `px(48.0)` for full-size hero/empty loaders).
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Wraps the morphing polygon in a circular `primary_container` backdrop when `true`.
    pub fn contained(mut self, contained: bool) -> Self {
        self.contained = contained;
        self
    }

    /// Overrides the morphing polygon fill color.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

impl RenderOnce for MorphLoader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let size_f32 = f32::from(self.size).max(12.0);
        let container_size = if self.contained && size_f32 < 44.0 {
            px(size_f32 + 10.0)
        } else {
            px(size_f32)
        };
        let mut indicator = LoadingIndicator::new(self.id, self.aria_label)
            .size(container_size)
            .contained(self.contained);
        if size_f32 < 44.0 {
            indicator = indicator.active_size(px(size_f32 * 0.84));
        }
        if let Some(fill) = self.color {
            indicator = indicator.indicator_color(fill);
        }
        indicator
    }
}

// ============================================================================
// SoftBurstEmblem (Real MaterialShapeView with MaterialShape::SoftBurst)
// ============================================================================

#[derive(Default)]
struct SoftBurstSpinState {
    last_health: Option<KernelHealthState>,
    spin_target: f32,
}

/// Expressive 10-lobe [`MaterialShape::SoftBurst`] emblem backed by
/// [`gpui_material::MaterialShapeView`], used for Verve's hero kernel/connection status badge.
///
/// Continuous gentle breathing runs strictly during transient [`KernelHealthState::Starting`]
/// (or when explicitly requested via [`Self::breathing`]). Resting states (`Running`, `Stopped`,
/// `Fault`) settle via a lively one-shot Material 3 Expressive spring spin/bloom and hold at `0fps`
/// idle once settled.
#[derive(IntoElement)]
pub struct SoftBurstEmblem {
    id: ElementId,
    size: Pixels,
    active: bool,
    breathing: Option<bool>,
    health: Option<KernelHealthState>,
    container_color: Option<Hsla>,
    core_color: Option<Hsla>,
    center_content: Option<AnyElement>,
}

impl SoftBurstEmblem {
    /// Creates a `44px` active [`SoftBurstEmblem`].
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            size: px(44.0),
            active: true,
            breathing: None,
            health: None,
            container_color: None,
            core_color: None,
            center_content: None,
        }
    }

    /// Sets the emblem's bounding square size (defaults to `44px`).
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Controls whether the emblem renders at full prominence (`true`) or dimmed (`false`).
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Explicitly enables or disables continuous gentle breathing oscillation.
    ///
    /// When unset, continuous breathing runs only while [`Self::health`] is
    /// [`KernelHealthState::Starting`] so resting states incur zero idle repaint cost.
    pub fn breathing(mut self, breathing: bool) -> Self {
        self.breathing = Some(breathing);
        self
    }

    /// Tints the emblem's polygon and core dot from a [`KernelHealthState`].
    pub fn health(mut self, state: KernelHealthState) -> Self {
        self.health = Some(state);
        self.active = matches!(
            state,
            KernelHealthState::Running | KernelHealthState::Starting
        );
        self
    }

    /// Explicitly overrides the SoftBurst polygon fill color.
    pub fn container_color(mut self, color: Hsla) -> Self {
        self.container_color = Some(color);
        self
    }

    /// Explicitly overrides the inner center dot color (ignored when [`Self::center_content`] is set).
    pub fn core_color(mut self, color: Hsla) -> Self {
        self.core_color = Some(color);
        self
    }

    /// Renders a custom centered element (e.g. a brand icon) inside the SoftBurst polygon instead
    /// of the default status core dot.
    pub fn center_content(mut self, content: impl IntoElement) -> Self {
        self.center_content = Some(content.into_any_element());
        self
    }
}

impl RenderOnce for SoftBurstEmblem {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let health = self.health;
        let (fill, core) = match (self.container_color, self.core_color) {
            (Some(fill), Some(core)) => (fill, core),
            (container_override, core_override) => with_theme_tokens(cx, |tokens| {
                let (default_bg, default_core) = match health {
                    Some(KernelHealthState::Running) => (tokens.primary_container, tokens.primary),
                    Some(KernelHealthState::Starting) => (tokens.warning_container, tokens.warning),
                    Some(KernelHealthState::Fault) => (tokens.error_container, tokens.error),
                    Some(KernelHealthState::Stopped) => {
                        (tokens.surface_container_high, tokens.on_surface_variant)
                    }
                    None => (tokens.primary_container, tokens.primary),
                };
                (
                    container_override.unwrap_or(default_bg),
                    core_override.unwrap_or(default_core),
                )
            }),
        };

        let reduced = cx.reduce_motion();
        let continuous_breathing = self
            .breathing
            .unwrap_or(matches!(health, Some(KernelHealthState::Starting)))
            && !reduced
            && window.is_visible()
            && window.is_window_active();

        let state =
            window.use_keyed_state((self.id.clone(), "soft-burst-spin-state"), cx, |_, _| {
                SoftBurstSpinState {
                    last_health: health,
                    spin_target: 0.0,
                }
            });

        // Fast path: avoid state.update() on settled frames where health is unchanged.
        let spin_target = {
            let current = state.read(cx);
            if current.last_health == health {
                current.spin_target
            } else {
                state.update(cx, |s, _| {
                    if s.last_health != health {
                        if matches!(health, Some(KernelHealthState::Running)) {
                            // Celebratory 72° (2-lobe symmetric) spin impulse when kernel comes online.
                            s.spin_target += TAU / 5.0;
                        } else if s.last_health.is_some() && health.is_some() {
                            // Subtle 36° (1-lobe symmetric) settle on other health transitions.
                            s.spin_target += TAU / 10.0;
                        }
                        s.last_health = health;
                    }
                    s.spin_target
                })
            }
        };

        let (spin_angle, center) = if reduced {
            let center = self.center_content.unwrap_or_else(|| {
                let target_core_ratio = match health {
                    Some(KernelHealthState::Running) => 0.30,
                    Some(KernelHealthState::Starting) => 0.27,
                    Some(KernelHealthState::Stopped | KernelHealthState::Fault) => 0.23,
                    None => 0.27,
                };
                let core_size = (f32::from(self.size) * target_core_ratio).clamp(6.0, 18.0);
                div()
                    .size(px(core_size))
                    .rounded_full()
                    .bg(core)
                    .into_any_element()
            });
            (spin_target, center)
        } else {
            let theme = current_material_theme(window, cx);
            let spin_motion = theme
                .motion
                .spec(MotionKind::Spatial, MotionSpeed::Slow, false);
            let spin_angle = animate(
                (self.id.clone(), "soft-burst-spin"),
                spin_target,
                spin_motion,
                window,
                cx,
            );
            let center = self.center_content.unwrap_or_else(|| {
                let bloom_motion = theme
                    .motion
                    .spec(MotionKind::Spatial, MotionSpeed::Fast, false);
                let target_core_ratio = match health {
                    Some(KernelHealthState::Running) => 0.30,
                    Some(KernelHealthState::Starting) => 0.27,
                    Some(KernelHealthState::Stopped | KernelHealthState::Fault) => 0.23,
                    None => 0.27,
                };
                let core_ratio = animate(
                    (self.id.clone(), "soft-burst-core-bloom"),
                    target_core_ratio,
                    bloom_motion,
                    window,
                    cx,
                )
                .clamp(0.18, 0.36);
                let core_size = (f32::from(self.size) * core_ratio).clamp(6.0, 18.0);
                div()
                    .size(px(core_size))
                    .rounded_full()
                    .bg(core)
                    .into_any_element()
            });
            (spin_angle, center)
        };

        let mut shape_view = MaterialShapeView::animated(self.id, MaterialShape::SoftBurst)
            .size(self.size)
            .container_color(fill)
            .rotation_radians(spin_angle)
            .child(center);
        if continuous_breathing {
            shape_view = shape_view
                .rotate_period(Duration::from_secs(18))
                .breathing(0.035, Duration::from_secs(4));
        }

        div()
            .flex_none()
            .when(!self.active, |el| el.opacity(0.68))
            .child(shape_view)
    }
}

// ============================================================================
// FloatingActionDock (Real gpui_material::Toolbar Floating Horizontal Pill)
// ============================================================================

/// Subtle vertical separator (`1px × 20px`) for grouping controls inside [`FloatingActionDock`].
#[derive(IntoElement)]
pub struct DockDivider;

impl Default for DockDivider {
    fn default() -> Self {
        Self::new()
    }
}

impl DockDivider {
    /// Creates a subtle vertical divider for [`FloatingActionDock`].
    pub const fn new() -> Self {
        Self
    }
}

impl RenderOnce for DockDivider {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let outline_variant = with_theme_tokens(cx, |tokens| tokens.outline_variant);
        div()
            .w(px(1.0))
            .h(px(20.0))
            .mx(px(2.0))
            .flex_none()
            .bg(outline_variant)
    }
}

/// Centered bottom floating pill action dock wrapping real [`gpui_material::Toolbar`]
/// (`ToolbarPlacement::Floating`, `ToolbarOrientation::Horizontal`).
///
/// Uses pure Material 3 tonal elevation (`Elevation::Level3` shadow + tonal surface fill, zero
/// `1px` border cage), accepts both standard [`ToolbarAction`] items and custom composite controls
/// passed via [`ParentElement::child`], and supports optional scroll-driven hide/reveal via
/// [`Self::track_scroll`], [`Self::scroll_state`], and [`Self::scroll_behavior`].
#[derive(IntoElement)]
pub struct FloatingActionDock {
    id: ElementId,
    aria_label: SharedString,
    actions: Vec<ToolbarAction>,
    color: ToolbarColor,
    bottom_offset: Pixels,
    scroll: Option<ScrollHandle>,
    scroll_state: Option<Entity<ToolbarScrollState>>,
    scroll_behavior: Option<ToolbarScrollBehavior>,
    children: Vec<AnyElement>,
}

impl FloatingActionDock {
    /// Creates a centered bottom floating [`FloatingActionDock`].
    pub fn new(id: impl Into<ElementId>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            actions: Vec::new(),
            color: ToolbarColor::Standard,
            bottom_offset: px(20.0),
            scroll: None,
            scroll_state: None,
            scroll_behavior: None,
            children: Vec::new(),
        }
    }

    /// Supplies standard Material [`ToolbarAction`] icon buttons rendered by [`Toolbar`].
    pub fn actions(mut self, actions: impl IntoIterator<Item = ToolbarAction>) -> Self {
        self.actions.extend(actions);
        self
    }

    /// Selects the Material 3 toolbar color preset ([`ToolbarColor::Standard`] or [`ToolbarColor::Vibrant`]).
    pub fn color(mut self, color: ToolbarColor) -> Self {
        self.color = color;
        self
    }

    /// Overrides the bottom offset from the viewport edge (defaults to `20px`).
    pub fn bottom_offset(mut self, offset: Pixels) -> Self {
        self.bottom_offset = offset;
        self
    }

    /// Links a scrollable content container's [`ScrollHandle`] to drive scroll-aware collapse/exit.
    pub fn track_scroll(mut self, scroll: &ScrollHandle) -> Self {
        self.scroll = Some(scroll.clone());
        self
    }

    /// Attaches a caller-owned [`ToolbarScrollState`] entity for scroll-driven hide/reveal.
    pub fn scroll_state(mut self, state: &Entity<ToolbarScrollState>) -> Self {
        self.scroll_state = Some(state.clone());
        self
    }

    /// Configures scroll thresholds, exit direction, and snap/fling motion via [`ToolbarScrollBehavior`].
    pub fn scroll_behavior(mut self, behavior: ToolbarScrollBehavior) -> Self {
        self.scroll_behavior = Some(behavior);
        self
    }
}

impl ParentElement for FloatingActionDock {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for FloatingActionDock {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (surface_fill, on_surface, secondary_container, on_secondary_container) =
            with_theme_tokens(cx, |tokens| {
                (
                    if tokens.is_dark {
                        tokens.surface_container_highest
                    } else {
                        tokens.surface_container_high
                    },
                    tokens.on_surface,
                    tokens.secondary_container,
                    tokens.on_secondary_container,
                )
            });
        let (lift, opacity) = if cx.reduce_motion() {
            (1.0_f32, 1.0_f32)
        } else {
            let theme = current_material_theme(window, cx);
            let lift_motion = theme
                .motion
                .spec(MotionKind::Spatial, MotionSpeed::Default, false);
            let alpha_motion = theme
                .motion
                .spec(MotionKind::Effects, MotionSpeed::Fast, false);
            let (lift, _) = animate_from(
                (self.id.clone(), "dock-enter-lift"),
                0.0,
                1.0,
                lift_motion,
                0.002,
                window,
                cx,
            );
            let (alpha, _) = animate_from(
                (self.id.clone(), "dock-enter-alpha"),
                0.0,
                1.0,
                alpha_motion,
                0.004,
                window,
                cx,
            );
            (lift, alpha.clamp(0.0, 1.0))
        };
        let bottom_px = f32::from(self.bottom_offset) - 18.0 * (1.0 - lift);

        let mut toolbar = Toolbar::new(self.id, self.aria_label, self.actions)
            .placement(ToolbarPlacement::Floating)
            .orientation(ToolbarOrientation::Horizontal)
            .color(self.color)
            .padding(LogicalEdges::symmetric(8.0, 6.0))
            .spacing(px(4.0));

        if self.color == ToolbarColor::Standard {
            toolbar = toolbar.colors(ToolbarColors {
                container: Some(surface_fill),
                content: Some(on_surface),
                selected_container: Some(secondary_container),
                selected_content: Some(on_secondary_container),
            });
        }

        if let Some(scroll) = self.scroll {
            toolbar = toolbar.track_scroll(&scroll);
        }
        if let Some(state) = self.scroll_state {
            toolbar = toolbar.scroll_state(&state);
        }
        if let Some(behavior) = self.scroll_behavior {
            toolbar = toolbar.scroll_behavior(behavior);
        }

        if !self.children.is_empty() {
            toolbar = toolbar.content(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .children(self.children),
            );
        }

        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(bottom_px))
            .when(opacity < 0.999, |el| el.opacity(opacity))
            .flex()
            .flex_row()
            .justify_center()
            .px(px(14.0))
            .child(div().flex_none().rounded_full().occlude().child(toolbar))
    }
}

// ============================================================================
// TonalPill & EmptyCanvas
// ============================================================================

/// Semantic tonal palette for [`TonalPill`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TonalPillTone {
    /// Neutral tonal pill (`surface_container_highest` / `on_surface`).
    #[default]
    Neutral,
    /// Primary tonal pill (`primary_container` / `on_primary_container`).
    Primary,
    /// Secondary tonal pill (`secondary_container` / `on_secondary_container`).
    Secondary,
    /// Tertiary tonal pill (`tertiary_container` / `on_tertiary_container`).
    Tertiary,
    /// Success tonal pill (`success_container` / `on_success_container`).
    Success,
    /// Warning tonal pill (`warning_container` / `on_warning_container`).
    Warning,
    /// Error tonal pill (`error_container` / `on_error_container`).
    Error,
    /// Info tonal pill (`info_container` / `on_info_container`).
    Info,
}

/// Compact M3 Expressive tonal pill tag with crisp `>= 12px` [`TypeRole::LabelMedium`] typography.
#[derive(IntoElement)]
pub struct TonalPill {
    label: SharedString,
    tone: TonalPillTone,
    leading_dot: bool,
    leading_icon: Option<AnyElement>,
}

impl TonalPill {
    /// Creates a neutral [`TonalPill`] displaying `label`.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tone: TonalPillTone::Neutral,
            leading_dot: false,
            leading_icon: None,
        }
    }

    /// Sets the semantic tonal palette.
    pub fn tone(mut self, tone: TonalPillTone) -> Self {
        self.tone = tone;
        self
    }

    /// Shows a crisp `6px` semantic dot before the label.
    pub fn leading_dot(mut self, show: bool) -> Self {
        self.leading_dot = show;
        self
    }

    /// Attaches a leading icon before the label.
    pub fn leading_icon(mut self, icon: impl IntoElement) -> Self {
        self.leading_icon = Some(icon.into_any_element());
        self
    }
}

impl RenderOnce for TonalPill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = self.tone;
        let (bg, fg, dot) = with_theme_tokens(cx, |tokens| match tone {
            TonalPillTone::Neutral => (
                tokens.surface_container_highest,
                tokens.on_surface,
                tokens.on_surface_variant,
            ),
            TonalPillTone::Primary => (
                tokens.primary_container,
                tokens.on_primary_container,
                tokens.primary,
            ),
            TonalPillTone::Secondary => (
                tokens.secondary_container,
                tokens.on_secondary_container,
                tokens.secondary,
            ),
            TonalPillTone::Tertiary => (
                tokens.tertiary_container,
                tokens.on_tertiary_container,
                tokens.tertiary,
            ),
            TonalPillTone::Success => (
                tokens.success_container,
                tokens.on_success_container,
                tokens.success,
            ),
            TonalPillTone::Warning => (
                tokens.warning_container,
                tokens.on_warning_container,
                tokens.warning,
            ),
            TonalPillTone::Error => (
                tokens.error_container,
                tokens.on_error_container,
                tokens.error,
            ),
            TonalPillTone::Info => (tokens.info_container, tokens.on_info_container, tokens.info),
        });

        let mut pill = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(bg)
            .text_color(fg);

        if let Some(icon) = self.leading_icon {
            pill = pill.child(icon);
        } else if self.leading_dot {
            pill = pill.child(div().size(px(6.0)).rounded_full().bg(dot));
        }

        pill.child(
            Text::label_medium(self.label)
                .emphasized(true)
                .color_override(fg),
        )
    }
}

/// Serene Editorial Sanctuary empty state delegating to native [`gpui_material::EmptyView`]
/// with an expressive [`MaterialShape::SoftBurst`] polygon icon container, crisp neutral tagline
/// (zero explanatory micro-prose), and optional distinct action button(s).
#[derive(IntoElement)]
pub struct EmptyCanvas {
    id: Option<ElementId>,
    title: SharedString,
    icon: Option<AnyElement>,
    icon_shape: MaterialShape,
    action: Option<AnyElement>,
    secondary_action: Option<AnyElement>,
}

impl EmptyCanvas {
    /// Creates an [`EmptyCanvas`] with a concise neutral state title.
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            id: None,
            title: title.into(),
            icon: None,
            icon_shape: MaterialShape::SoftBurst,
            action: None,
            secondary_action: None,
        }
    }

    /// Assigns an explicit stable [`ElementId`] forwarded to [`gpui_material::EmptyView`].
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Places a non-interactive icon inside the expressive polygon backdrop container.
    pub fn icon(mut self, icon: impl IntoElement) -> Self {
        self.icon = Some(icon.into_any_element());
        self
    }

    /// Overrides the expressive [`MaterialShape`] polygon backdrop for [`Self::icon`]
    /// (defaults to [`MaterialShape::SoftBurst`]).
    pub fn icon_shape(mut self, shape: MaterialShape) -> Self {
        self.icon_shape = shape;
        self
    }

    /// Attaches a real primary or tonal action button beneath the state title.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    /// Attaches an optional secondary action button alongside [`Self::action`].
    pub fn secondary_action(mut self, action: impl IntoElement) -> Self {
        self.secondary_action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyCanvas {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let id = self.id.unwrap_or_else(|| {
            ElementId::Name(SharedString::from(format!("empty:{}", self.title)))
        });
        let mut view = EmptyView::new(id, self.title)
            .icon_container_shape(self.icon_shape)
            .icon_container_color_role(
                ColorRole::SecondaryContainer,
                ColorRole::OnSecondaryContainer,
            );
        if let Some(icon) = self.icon {
            view = view.icon(icon);
        }
        if let Some(action) = self.action {
            view = view.primary_action(action);
        }
        if let Some(secondary) = self.secondary_action {
            view = view.secondary_action(secondary);
        }
        div().w_full().py(px(16.0)).child(view)
    }
}

/// Constructs a borderless Editorial Sanctuary [`gpui_material::Collapsible`] preconfigured with
/// zero `1px` perimeter border (`.bordered(false)`), no header-body divider (`.divider(false)`),
/// and expressive `20px` rounded corners.
pub fn editorial_collapsible(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    open: bool,
) -> Collapsible {
    Collapsible::new(id, title, open)
        .bordered(false)
        .divider(false)
        .shape(CornerShape::uniform(20.0))
}

// ============================================================================
// Lively Material 3 Expressive Motion Primitives (Zero-Idle-Cost Springs)
// ============================================================================

/// Material 3 Expressive directional Shared-Axis X (or vertical fade-through when `direction == 0`)
/// transition wrapper with elastic spring overshoot and `0fps` idle rest once settled.
///
/// - `direction > 0`: slides forward from `+distance -> 0px` (`Spatial/Default`) + `Effects/Fast` opacity.
/// - `direction < 0`: slides backward from `-distance -> 0px` (`Spatial/Default`) + `Effects/Fast` opacity.
/// - `direction == 0`: vertical fade-through lift from `+distance -> 0px` (`Spatial/Fast`, default `10px`) + `Effects/Fast` opacity.
/// - Respects `cx.reduce_motion()` by snapping immediately to settled state.
#[derive(IntoElement)]
pub struct SharedAxisTransition {
    id: ElementId,
    direction: i8,
    distance: Option<Pixels>,
    fill_parent: bool,
    animate_on_mount: bool,
    children: Vec<AnyElement>,
}

impl SharedAxisTransition {
    /// Creates a directional [`SharedAxisTransition`] (`direction` in `-1 | 0 | 1`).
    pub fn new(id: impl Into<ElementId>, direction: i8) -> Self {
        Self {
            id: id.into(),
            direction: direction.signum(),
            distance: None,
            fill_parent: false,
            animate_on_mount: true,
            children: Vec::new(),
        }
    }

    /// Creates a non-directional vertical fade-through transition (`direction == 0`).
    pub fn fade_through(id: impl Into<ElementId>) -> Self {
        Self::new(id, 0)
    }

    /// Overrides the starting travel distance (defaults to `28px` horizontal or `10px` vertical).
    pub fn distance(mut self, distance: Pixels) -> Self {
        self.distance = Some(distance);
        self
    }

    /// Stretches the transition container with `.flex_1().min_h_0()` when `true` (ideal for
    /// full-viewport route outlets and split panes; keep `false` inside scrollable columns).
    pub fn fill_parent(mut self, fill: bool) -> Self {
        self.fill_parent = fill;
        self
    }

    /// Controls whether this mount triggers the entrance spring (defaults to `true`).
    pub fn animate_on_mount(mut self, animate: bool) -> Self {
        self.animate_on_mount = animate;
        self
    }
}

impl ParentElement for SharedAxisTransition {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for SharedAxisTransition {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let reduced = cx.reduce_motion() || !self.animate_on_mount;
        let (dx, dy, opacity) = if reduced {
            (0.0_f32, 0.0_f32, 1.0_f32)
        } else {
            let theme = current_material_theme(window, cx);
            let alpha_spec = theme
                .motion
                .spec(MotionKind::Effects, MotionSpeed::Fast, false);
            let (alpha, _) = animate_from(
                (self.id.clone(), "axis-alpha"),
                0.0,
                1.0,
                alpha_spec,
                0.004,
                window,
                cx,
            );
            if self.direction == 0 {
                let start_y = self.distance.map(f32::from).unwrap_or(10.0).abs();
                let y_spec = theme
                    .motion
                    .spec(MotionKind::Spatial, MotionSpeed::Fast, false);
                let (dy, _) = animate_from(
                    (self.id.clone(), "axis-y"),
                    start_y,
                    0.0,
                    y_spec,
                    0.05,
                    window,
                    cx,
                );
                (0.0, dy, alpha.clamp(0.0, 1.0))
            } else {
                let start_x =
                    f32::from(self.direction) * self.distance.map(f32::from).unwrap_or(28.0).abs();
                let x_spec = theme
                    .motion
                    .spec(MotionKind::Spatial, MotionSpeed::Default, false);
                let (dx, _) = animate_from(
                    (self.id.clone(), "axis-x"),
                    start_x,
                    0.0,
                    x_spec,
                    0.05,
                    window,
                    cx,
                );
                (dx, 0.0, alpha.clamp(0.0, 1.0))
            }
        };

        let inner = div()
            .w_full()
            .min_w_0()
            .when(self.fill_parent, |el| el.flex_1().min_h_0())
            .flex()
            .flex_col()
            .when(dx.abs() >= 0.05, |el| el.ml(px(dx)).mr(px(-dx)))
            .when(dy.abs() >= 0.05, |el| el.mt(px(dy)).mb(px(-dy)))
            .when(opacity < 0.999, |el| el.opacity(opacity))
            .children(self.children);

        div()
            .id(self.id)
            .w_full()
            .min_w_0()
            .when(self.fill_parent, |el| el.flex_1().min_h_0())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(inner)
    }
}

/// Reusable Material 3 Expressive progressive-disclosure container that smoothly reveals its
/// children with a `Fast Spatial` vertical spring slide (`-8px -> 0px`) and `Fast Effects`
/// opacity fade whenever `open` transitions from `false` to `true`.
///
/// Unmounts cleanly when `open` is `false`, respects `cx.reduce_motion()`, and sits at `0fps`
/// idle once settled.
#[derive(IntoElement)]
pub struct AnimatedDisclosure {
    id: ElementId,
    open: bool,
    offset: Pixels,
    children: Vec<AnyElement>,
}

impl AnimatedDisclosure {
    /// Creates an [`AnimatedDisclosure`] gated by `open`.
    pub fn new(id: impl Into<ElementId>, open: bool) -> Self {
        Self {
            id: id.into(),
            open,
            offset: px(-8.0),
            children: Vec::new(),
        }
    }

    /// Overrides the starting vertical slide offset on reveal (defaults to `-8px`).
    pub fn offset(mut self, offset: Pixels) -> Self {
        self.offset = offset;
        self
    }
}

impl ParentElement for AnimatedDisclosure {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for AnimatedDisclosure {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        render_disclosure_reveal(self.id, f32::from(self.offset), self.children, window, cx)
    }
}

/// One-shot Material 3 Expressive mount reveal wrapper (`-10px -> 0px` `Spatial/Fast` spring +
/// `0 -> 1` `Effects/Fast` opacity fade) for conditionally mounted disclosure sections such as
/// expanded proxy node grids, connection metadata drawers, and advanced settings panels.
///
/// Snaps immediately on `cx.reduce_motion()` and consumes `0fps` once settled.
#[derive(IntoElement)]
pub struct DisclosureReveal {
    id: ElementId,
    offset: Pixels,
    content: AnyElement,
}

impl DisclosureReveal {
    /// Creates a [`DisclosureReveal`] wrapping `content`.
    pub fn new(id: impl Into<ElementId>, content: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            offset: px(-10.0),
            content: content.into_any_element(),
        }
    }

    /// Overrides the starting vertical slide offset on mount (defaults to `-10px`).
    pub fn offset(mut self, offset: Pixels) -> Self {
        self.offset = offset;
        self
    }
}

impl RenderOnce for DisclosureReveal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        render_disclosure_reveal(
            self.id,
            f32::from(self.offset),
            std::iter::once(self.content),
            window,
            cx,
        )
    }
}

fn render_disclosure_reveal(
    id: ElementId,
    start_offset_y: f32,
    children: impl IntoIterator<Item = AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let reduced = cx.reduce_motion();
    let (dy, opacity) = if reduced {
        (0.0_f32, 1.0_f32)
    } else {
        let theme = current_material_theme(window, cx);
        let y_spec = theme
            .motion
            .spec(MotionKind::Spatial, MotionSpeed::Fast, false);
        let alpha_spec = theme
            .motion
            .spec(MotionKind::Effects, MotionSpeed::Fast, false);
        let (dy, _) = animate_from(
            (id.clone(), "disclosure-y"),
            start_offset_y,
            0.0,
            y_spec,
            0.05,
            window,
            cx,
        );
        let (alpha, _) = animate_from(
            (id.clone(), "disclosure-alpha"),
            0.0,
            1.0,
            alpha_spec,
            0.004,
            window,
            cx,
        );
        (dy, alpha.clamp(0.0, 1.0))
    };

    let animating = dy.abs() >= 0.05 || opacity < 0.999;
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .when(animating, |el| el.overflow_hidden())
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .when(dy.abs() >= 0.05, |el| el.mt(px(dy)).mb(px(-dy)))
                .when(opacity < 0.999, |el| el.opacity(opacity))
                .children(children),
        )
        .into_any_element()
}

/// Spring-rotating Material 3 Expressive disclosure chevron (`0 <-> PI` via `Spatial/Fast`),
/// replacing abrupt two-symbol expand/collapse swaps with fluid elastic rotation at `0fps` idle.
#[derive(IntoElement)]
pub struct AnimatedChevron {
    id: ElementId,
    expanded: bool,
    size: Pixels,
    color: Option<Hsla>,
}

impl AnimatedChevron {
    /// Creates an [`AnimatedChevron`] pointing down when `expanded` is `false` and rotating
    /// smoothly `180°` upward when `expanded` is `true`.
    pub fn new(id: impl Into<ElementId>, expanded: bool) -> Self {
        Self {
            id: id.into(),
            expanded,
            size: px(18.0),
            color: None,
        }
    }

    /// Sets the chevron icon size in logical pixels (defaults to `18px`).
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Overrides the chevron icon color (defaults to `on_surface_variant`).
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

impl RenderOnce for AnimatedChevron {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let target_angle = if self.expanded { PI } else { 0.0 };
        let angle = if cx.reduce_motion() {
            target_angle
        } else {
            let theme = current_material_theme(window, cx);
            let motion = theme
                .motion
                .spec(MotionKind::Spatial, MotionSpeed::Fast, false);
            animate(
                (self.id.clone(), "chevron-angle"),
                target_angle,
                motion,
                window,
                cx,
            )
        };
        let color = self
            .color
            .unwrap_or_else(|| with_theme_tokens(cx, |tokens| tokens.on_surface_variant));

        div()
            .id(self.id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::svg_data(Arc::clone(&SPLIT_CHEVRON_SVG))
                    .size(self.size)
                    .color_override(color)
                    .rotate(Radians(angle)),
            )
    }
}
