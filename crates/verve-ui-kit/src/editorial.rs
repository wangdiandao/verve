//! Concept C ("Editorial Sanctuary") Material 3 Expressive UI primitives for Verve.
//!
//! Built on top of real `gpui-material 0.4.3` widgets, spring motion, and shape polygons,
//! following M3 Expressive tonal hierarchy, segmented containment (`24px` outer / `4px` inner),
//! zero nested `1px` box borders, and zero dim explanatory micro-copy.

use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement,
    Pixels, Radians, RenderOnce, Role, SharedString, StatefulInteractiveElement, Styled, Window,
    canvas, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt;
use gpui_material::foundation::{
    LoopClock, ShapeFit, ShapeMorphSequence, ShapePolygon, animate, current_material_theme,
    is_bounds_visible,
};
use gpui_material::theme::{
    ColorRole, CornerShape, Elevation, LogicalEdges, MaterialShape, MotionKind, MotionSpeed,
    TypeRole,
};
use gpui_material::{
    ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize, Icon, LinearProgress,
    LoadingIndicator, Menu, MenuItem, MenuSurfaceStyle, ProgressShape, SemanticTone, Text, Toolbar,
    ToolbarAction, ToolbarColor, ToolbarColors, ToolbarOrientation, ToolbarPlacement,
};

use crate::primitives::segmented_group;
use crate::theme::{KernelHealthState, theme_tokens};

const MORPH_INTERVAL_SECS: f32 = 0.65;
const COMPACT_MORPH_THRESHOLD_PX: f32 = 44.0;

static COMPACT_MORPH_SEQUENCE: LazyLock<ShapeMorphSequence> = LazyLock::new(|| {
    ShapeMorphSequence::new(
        [
            MaterialShape::SoftBurst,
            MaterialShape::Cookie9Sided,
            MaterialShape::Pentagon,
            MaterialShape::Pill,
            MaterialShape::Sunny,
            MaterialShape::Cookie4Sided,
            MaterialShape::Oval,
        ],
        true,
    )
    .expect("default 7-shape M3 Expressive loading sequence must construct")
});

static SOFT_BURST_POLYGON: LazyLock<ShapePolygon> =
    LazyLock::new(|| ShapePolygon::material(MaterialShape::SoftBurst));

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
        let tokens = theme_tokens(cx);
        let side = f32::from(self.size).max(16.0);
        let radius = px((side * 0.34).round());
        let glyph_size = px(side * (18.0 / 32.0));

        let mark = div()
            .size(px(side))
            .rounded(radius)
            .flex_none()
            .bg(tokens.primary_container)
            .text_color(tokens.on_primary_container)
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::svg_data(Arc::clone(&VERVE_LOGO_MARK_SVG))
                    .size(glyph_size)
                    .color_override(tokens.on_primary_container),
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

/// Calm Material 3 Expressive split button matching Concept C:
/// - Leading action pill (`999px 6px 6px 999px`) on `secondary_container` / `on_secondary_container`
/// - `2px` gap
/// - Trailing chevron trigger (`6px 999px 999px 6px`) that spring-morphs into a full pill on
///   `primary` / `on_primary` and smoothly rotates its chevron `180°` when its rounded elevated
///   [`Menu`] (`editorial_menu_style()`) opens.
// UPSTREAM(gpui-material): `gpui_material::SplitButton` constructs its internal `Menu::composed`
// without exposing `.menu_appearance(...)`, leaving dropdown popups at `CornerRole::ExtraSmall`
// (4dp) and snapping the chevron angle instantaneously. `EditorialSplitButton` composes real
// `gpui_material::Menu::composed` with `editorial_menu_style()` and `Expressive` Fast Spatial springs.
#[derive(IntoElement)]
pub struct EditorialSplitButton {
    id: ElementId,
    label: SharedString,
    menu_label: SharedString,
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
            leading_content: None,
            menu_items: menu_items.into_iter().collect(),
            height: px(36.0),
            disabled: false,
            menu_disabled: false,
            menu_anchor: Anchor::TopRight,
            on_activate: None,
        }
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let theme = current_material_theme(window, cx);
        let motion = theme
            .motion
            .spec(MotionKind::Spatial, MotionSpeed::Fast, cx.reduce_motion());

        let open_state = window.use_keyed_state((self.id.clone(), "split-open"), cx, |_, _| false);
        let open = *open_state.read(cx);
        let trail_focus = window
            .use_keyed_state((self.id.clone(), "split-trail-focus"), cx, |_, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone();

        let height_f32 = f32::from(self.height).max(28.0);
        let full_pill_r = height_f32 * 0.5;
        let inner_r = animate(
            (self.id.clone(), "split-trail-inner-r"),
            if open { full_pill_r } else { 6.0 },
            motion,
            window,
            cx,
        )
        .clamp(6.0, full_pill_r);
        let chevron_angle = animate(
            (self.id.clone(), "split-chevron-angle"),
            if open { PI } else { 0.0 },
            motion,
            window,
            cx,
        );

        let container_bg = tokens.secondary_container;
        let container_fg = tokens.on_secondary_container;
        let container_hover = container_bg.blend(container_fg.opacity(0.08));

        let leading_inner = self.leading_content.unwrap_or_else(|| {
            Text::label_large(self.label.clone())
                .emphasized(true)
                .color_override(container_fg)
                .into_any_element()
        });

        let leading_id = ElementId::from((self.id.clone(), "primary"));
        let leading_btn = div()
            .id(leading_id)
            .role(Role::Button)
            .aria_label(self.label)
            .h(px(height_f32))
            .px(px(14.0))
            .rounded_tl(px(999.0))
            .rounded_bl(px(999.0))
            .rounded_tr(px(6.0))
            .rounded_br(px(6.0))
            .bg(container_bg)
            .text_color(container_fg)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .when(self.disabled, |s| s.opacity(0.48))
            .when(!self.disabled, |s| {
                s.cursor_pointer()
                    .hover(move |h| h.bg(container_hover))
                    .active(|a| a.rounded_tl(px(14.0)).rounded_bl(px(14.0)))
            })
            .when_some(self.on_activate.filter(|_| !self.disabled), |s, cb| {
                s.on_click(move |_, window, cx| cb(window, cx))
            })
            .child(leading_inner);

        #[cfg(any(test, feature = "test-support"))]
        let leading_btn = leading_btn.test_support();

        let trail_bg = if open { tokens.primary } else { container_bg };
        let trail_fg = if open {
            tokens.on_primary
        } else {
            container_fg
        };
        let trail_hover = trail_bg.blend(trail_fg.opacity(0.08));
        let trail_disabled = self.menu_disabled || self.menu_items.is_empty();
        let trail_id = ElementId::from((self.id.clone(), "secondary"));
        let menu_label = self.menu_label;

        let build_trail = move |is_open: bool| {
            let btn = div()
                .id(trail_id)
                .role(Role::Button)
                .aria_label(menu_label)
                .aria_expanded(is_open)
                .track_focus(&trail_focus)
                .w(px(34.0))
                .h(px(height_f32))
                .rounded_tl(px(inner_r))
                .rounded_bl(px(inner_r))
                .rounded_tr(px(999.0))
                .rounded_br(px(999.0))
                .bg(trail_bg)
                .text_color(trail_fg)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(trail_disabled, |s| s.opacity(0.48))
                .when(!trail_disabled, |s| {
                    s.cursor_pointer().hover(move |h| h.bg(trail_hover))
                })
                .child(
                    Icon::svg_data(Arc::clone(&SPLIT_CHEVRON_SVG))
                        .size(px(16.0))
                        .color_override(trail_fg)
                        .rotate(Radians(chevron_angle)),
                );

            #[cfg(any(test, feature = "test-support"))]
            return btn.test_support().into_any_element();

            #[cfg(not(any(test, feature = "test-support")))]
            btn.into_any_element()
        };

        let trailing = if trail_disabled {
            build_trail(false)
        } else {
            let open_entity = open_state.clone();
            Menu::composed(
                (self.id.clone(), "menu"),
                self.menu_items,
                move |is_open, _toggle| build_trail(is_open),
            )
            .anchor(self.menu_anchor)
            .offset(px(8.0))
            .appearance(editorial_menu_style())
            .open(open)
            .on_open_change(move |requested, window, cx| {
                open_entity.update(cx, |slot, _| *slot = requested);
                window.refresh();
            })
            .into_any_element()
        };

        let root = div()
            .id(self.id)
            .role(Role::Group)
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .child(leading_btn)
            .child(trailing);

        #[cfg(any(test, feature = "test-support"))]
        return root.test_support().into_any_element();

        #[cfg(not(any(test, feature = "test-support")))]
        root.into_any_element()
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
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .w_full()
            .max_w(self.max_width)
            .mx_auto()
            .px(px(28.0))
            .pt(self.padding_top)
            .pb(self.bottom_clearance)
            .flex()
            .flex_col()
            .gap(self.gap)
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
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let (bg, fg) = if self.selected {
            (tokens.primary_container, tokens.on_primary_container)
        } else if self.expanded {
            (tokens.surface_container, tokens.on_surface)
        } else {
            (tokens.surface_container_low, tokens.on_surface)
        };

        let (top_r, bottom_r) = if self.selected {
            (px(18.0), px(18.0))
        } else if self.expanded {
            (px(22.0), px(22.0))
        } else {
            match self.position {
                SegmentedPosition::First => (px(24.0), px(4.0)),
                SegmentedPosition::Middle => (px(4.0), px(4.0)),
                SegmentedPosition::Last => (px(4.0), px(24.0)),
                SegmentedPosition::Only => (px(24.0), px(24.0)),
            }
        };

        let base = div()
            .w_full()
            .px(self.padding_x)
            .py(self.padding_y)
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
            let hover_bg = if self.selected {
                tokens.primary_container
            } else {
                tokens.surface_container
            };
            let clickable = self.clickable || self.on_click.is_some();
            let row = base
                .id(id)
                .when_some(self.aria_label, |el, label| el.aria_label(label))
                .when(self.selected, |el| el.aria_selected(true))
                .when(clickable, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg).rounded(px(18.0)))
                })
                .when_some(self.on_click, |el, handler| {
                    el.on_click(move |_, window, cx| handler(window, cx))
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
/// [`gpui_base::Switch`], spring-morphing between full pill (`29px` radius) when inactive
/// and rounded-rectangle (`18px` radius) when active, pairing a bold label + icon on the left
/// with a crisp tonal status pill on the right.
// UPSTREAM(gpui-material): `gpui_material::ToggleButton` is locked to discrete `ControlSize`
// heights (56dp Medium / 96dp Large) and centers intrinsic content with no `full_width` or
// split left/right (`justify_between`) slot support. We back `HeroTogglePill` directly with
// `gpui_base::Switch` (single truthful AccessKit `Role::Switch` + keyboard/disabled semantics)
// and `gpui_material::foundation::animate` (`MotionScheme::Expressive` Fast Spatial springs)
// for authentic 29px <-> 18px corner morphing.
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
        let tokens = theme_tokens(cx);
        let theme = current_material_theme(window, cx);
        let motion = theme
            .motion
            .spec(MotionKind::Spatial, MotionSpeed::Fast, cx.reduce_motion());
        let target_radius = if self.checked { 18.0 } else { 29.0 };
        let radius = animate(
            (self.id.clone(), "hero-toggle-radius"),
            target_radius,
            motion,
            window,
            cx,
        )
        .clamp(14.0, 29.0);

        let (bg, fg, badge_bg, badge_fg, hover_bg) = if self.checked {
            match self.tone {
                HeroToggleTone::Primary => (
                    tokens.primary_container,
                    tokens.on_primary_container,
                    tokens.primary,
                    tokens.on_primary,
                    tokens
                        .primary_container
                        .blend(tokens.on_primary_container.opacity(0.06)),
                ),
                HeroToggleTone::Tertiary => (
                    tokens.tertiary_container,
                    tokens.on_tertiary_container,
                    tokens.tertiary,
                    tokens.on_tertiary,
                    tokens
                        .tertiary_container
                        .blend(tokens.on_tertiary_container.opacity(0.06)),
                ),
            }
        } else {
            (
                tokens.surface_container_high,
                tokens.on_surface,
                tokens.surface_container_low,
                tokens.on_surface_variant,
                tokens.surface_container_highest,
            )
        };

        let disabled = self.disabled;
        let on_change = self.on_change;

        let mut leading = div()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .text_color(fg);
        if let Some(icon) = self.icon {
            leading = leading.child(div().flex_none().child(icon));
        }
        leading = leading.child(
            Text::title_medium(self.label.clone())
                .emphasized(true)
                .color_override(fg),
        );

        let mut el = gpui_base::Switch::new(self.id)
            .checked(self.checked)
            .disabled(disabled)
            .accessibility_label(self.label)
            .w_full()
            .flex_1()
            .min_w(px(200.0))
            .h(px(58.0))
            .px(px(20.0))
            .rounded(px(radius))
            .bg(bg)
            .text_color(fg)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .when(disabled, |s| s.opacity(0.48))
            .when(!disabled, |s| {
                s.cursor_pointer().hover(move |h| h.bg(hover_bg))
            })
            .when_some(on_change, |s, cb| {
                s.on_change(move |next_state, _, window, cx| {
                    cb(next_state, window, cx);
                })
            })
            .child(leading);

        if let Some(status) = self.status_label {
            el = el.child(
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
                    ),
            );
        }

        el.into_any_element()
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

    /// Invoked with the newly selected option `id` when the user chooses a segment.
    pub fn on_change(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ModeButtonGroup {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let items = self.options.into_iter().map(|opt| {
            let mut item = ButtonGroupItem::new(opt.id, opt.label).disabled(opt.disabled);
            if let Some(factory) = opt.icon {
                item = item.leading_icon(move || factory());
            }
            item
        });

        let mut group = ButtonGroup::connected(self.id, self.aria_label, items)
            .size(self.size)
            .selection(ButtonGroupSelection::SingleRequired, [self.selected]);

        if let Some(handler) = self.on_change {
            group = group.on_change(move |selection, window, cx| {
                if let Some(first) = selection.into_iter().next() {
                    handler(first, window, cx);
                }
            });
        }

        div()
            .flex_none()
            .p(px(4.0))
            .rounded_full()
            .bg(tokens.surface_container_low)
            .child(segmented_group(group))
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
    wave_speed: Pixels,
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
            wave_speed: px(18.0),
        }
    }

    /// Switches to determinate mode with progress fraction in `0.0..=1.0`.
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

    /// Sets the wave travel speed in logical pixels per second (defaults to `18px/s`).
    pub fn wave_speed(mut self, speed: Pixels) -> Self {
        self.wave_speed = speed;
        self
    }
}

impl RenderOnce for WavyQuotaBar {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut progress = LinearProgress::new(self.id, self.aria_label)
            .shape(ProgressShape::Wavy)
            .tone(self.tone)
            .wavelength(self.wavelength)
            .wave_speed(self.wave_speed)
            .wave_amplitude_by(|p| if p > 0.03 && p < 0.98 { 1.0 } else { 0.0 });
        if let Some(value) = self.value {
            progress = progress.value(value);
        }
        progress
    }
}

// ============================================================================
// MorphLoader (M3 Expressive 7-Shape Polygon Morphing Loader)
// ============================================================================

struct CompactMorphClock {
    clock: LoopClock,
    visible: bool,
}

impl Default for CompactMorphClock {
    fn default() -> Self {
        Self {
            clock: LoopClock::default(),
            visible: true,
        }
    }
}

/// Material 3 Expressive 7-shape polygon morphing loader (`SoftBurst -> Cookie9Sided -> Pentagon
/// -> Pill -> Sunny -> Cookie4Sided -> Oval`).
///
/// Delegates to real [`gpui_material::LoadingIndicator`] at standard sizes (`>= 44px`), and uses
/// `gpui_material`'s own [`ShapeMorphSequence`] + [`LoopClock`] directly when a compact inline
/// size (`16px..44px`) is requested for chips, buttons, and table rows.
// UPSTREAM(gpui-material): `gpui_material::LoadingIndicator` hardcodes `CONTAINER_SIZE = 48.` and
// `ACTIVE_SIZE = 38.` with no `.size(Pixels)` builder, preventing compact inline (16px–28px) use.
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let size_f32 = f32::from(self.size).max(12.0);
        if size_f32 >= COMPACT_MORPH_THRESHOLD_PX {
            let mut indicator =
                LoadingIndicator::new(self.id, self.aria_label).contained(self.contained);
            if let Some(fill) = self.color {
                indicator = indicator.indicator_color(fill);
            }
            return indicator.into_any_element();
        }

        let tokens = theme_tokens(cx);
        let fill = self.color.unwrap_or(if self.contained {
            tokens.on_primary_container
        } else {
            tokens.primary
        });
        let container_size = if self.contained {
            px(size_f32 + 10.0)
        } else {
            px(size_f32)
        };
        let active_extent = px(size_f32 * 0.84);
        let reduced = cx.reduce_motion();
        let running = !reduced && window.is_window_active() && window.is_visible();
        let state = window.use_keyed_state((self.id.clone(), "compact-morph"), cx, |_, _| {
            CompactMorphClock::default()
        });
        let now = cx.background_executor().now();
        let phase = state.update(cx, |s, _| {
            s.clock
                .advance(now, running && s.visible, reduced)
                .as_secs_f32()
                / MORPH_INTERVAL_SECS
        });

        let paint_state = state.clone();
        let morph_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let visible = is_bounds_visible(bounds, window);
                let now = cx.background_executor().now();
                paint_state.update(cx, |s, _| {
                    if s.visible != visible {
                        s.visible = visible;
                        if !visible {
                            s.clock.pause(now);
                        }
                    }
                });
                if !visible {
                    return;
                }
                let seq = &*COMPACT_MORPH_SEQUENCE;
                let count = seq.step_count();
                let step_floor = phase.floor();
                let step = (step_floor as usize) % count;
                let time = phase.fract() * MORPH_INTERVAL_SECS;
                let freq = 200.0_f32.sqrt();
                let damped = freq * 0.8 * time;
                let progress = (1.0
                    - (-0.6 * freq * time).exp() * (damped.cos() + 0.75 * damped.sin()))
                .clamp(0.0, 1.0);
                let angle = (phase * MORPH_INTERVAL_SECS / 4.666
                    + (1.0 + step_floor + progress) / 4.0)
                    * TAU;
                if let Some(shape) =
                    seq.sample_step_in_envelope(step, progress, bounds, active_extent, angle)
                {
                    window.paint_path(shape.fill_path().clone(), fill);
                }
                if running {
                    window.request_animation_frame();
                }
            },
        )
        .size_full();

        gpui_base::Progress::new(self.id)
            .indeterminate(true)
            .accessibility_label(self.aria_label)
            .size(container_size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(self.contained, |el| {
                el.rounded_full().bg(tokens.primary_container)
            })
            .child(morph_canvas)
            .into_any_element()
    }
}

// ============================================================================
// SoftBurstEmblem (Real MaterialShape::SoftBurst Breathing Emblem)
// ============================================================================

struct SoftBurstClock {
    clock: LoopClock,
    visible: bool,
}

impl Default for SoftBurstClock {
    fn default() -> Self {
        Self {
            clock: LoopClock::default(),
            visible: true,
        }
    }
}

/// Expressive 10-lobe [`MaterialShape::SoftBurst`] emblem with gentle breathing rotation when active,
/// used for Verve's hero kernel/connection status badge and brand crest.
// UPSTREAM(gpui-material): `gpui_material_foundation` exposes `Shape` and 35 `MaterialShape`
// polygons, but does not ship a declarative `IntoElement` shape widget with optional child overlay.
#[derive(IntoElement)]
pub struct SoftBurstEmblem {
    id: ElementId,
    size: Pixels,
    active: bool,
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

    /// Enables gentle breathing rotation when `true`, or renders calm & dimmed when `false`.
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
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
        let tokens = theme_tokens(cx);
        let (default_bg, default_core) = match self.health {
            Some(KernelHealthState::Running) => (tokens.primary_container, tokens.primary),
            Some(KernelHealthState::Starting) => (tokens.warning_container, tokens.warning),
            Some(KernelHealthState::Fault) => (tokens.error_container, tokens.error),
            Some(KernelHealthState::Stopped) => {
                (tokens.surface_container_high, tokens.on_surface_variant)
            }
            None => (tokens.primary_container, tokens.primary),
        };
        let fill = self.container_color.unwrap_or(default_bg);
        let core = self.core_color.unwrap_or(default_core);

        let reduced = cx.reduce_motion();
        let running = self.active && !reduced && window.is_window_active() && window.is_visible();
        let state = window.use_keyed_state((self.id.clone(), "soft-burst-clock"), cx, |_, _| {
            SoftBurstClock::default()
        });
        let now = cx.background_executor().now();
        let elapsed = state.update(cx, |s, _| {
            s.clock
                .advance(now, running && s.visible, reduced)
                .as_secs_f32()
        });
        // Calm 14-second breathing oscillation (+/- 12 degrees) mirroring Concept C.
        let angle = if running {
            (elapsed * (TAU / 14.0)).sin() * 0.21
        } else {
            0.0
        };

        let paint_state = state.clone();
        let bg_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let visible = is_bounds_visible(bounds, window);
                let now = cx.background_executor().now();
                paint_state.update(cx, |s, _| {
                    if s.visible != visible {
                        s.visible = visible;
                        if !visible {
                            s.clock.pause(now);
                        }
                    }
                });
                if !visible {
                    return;
                }
                if let Some(shape) =
                    SOFT_BURST_POLYGON.to_shape_with(bounds, ShapeFit::Contain, angle)
                {
                    window.paint_path(shape.fill_path().clone(), fill);
                }
                if running {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .inset_0();

        let core_size = (f32::from(self.size) * 0.27).clamp(6.0, 16.0);
        let center = self.center_content.unwrap_or_else(|| {
            div()
                .size(px(core_size))
                .rounded_full()
                .bg(core)
                .into_any_element()
        });

        div()
            .id(self.id)
            .relative()
            .size(self.size)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(!self.active, |el| el.opacity(0.68))
            .child(bg_canvas)
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(center),
            )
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
        let tokens = theme_tokens(cx);
        div()
            .w(px(1.0))
            .h(px(20.0))
            .mx(px(2.0))
            .flex_none()
            .bg(tokens.outline_variant)
    }
}

/// Centered bottom floating pill action dock wrapping real [`gpui_material::Toolbar`]
/// (`ToolbarPlacement::Floating`, `ToolbarOrientation::Horizontal`).
///
/// Accepts both standard [`ToolbarAction`] items and custom labeled pill controls passed via
/// [`ParentElement::child`] (forwarded into `Toolbar::content(...)`), floating cleanly over the
/// bottom of a relative page root without blocking pointer events outside the pill.
// UPSTREAM(gpui-material): `ToolbarAction` only renders icon-only circular 48dp buttons inline
// (its label is accessible/overflow only). To support Concept C's labeled contextual dock pills,
// we wrap custom labeled controls inside `Toolbar::content(...)`.
#[derive(IntoElement)]
pub struct FloatingActionDock {
    id: ElementId,
    aria_label: SharedString,
    actions: Vec<ToolbarAction>,
    color: ToolbarColor,
    bottom_offset: Pixels,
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
}

impl ParentElement for FloatingActionDock {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for FloatingActionDock {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mut toolbar = Toolbar::new(self.id, self.aria_label, self.actions)
            .placement(ToolbarPlacement::Floating)
            .orientation(ToolbarOrientation::Horizontal)
            .color(self.color)
            .padding(LogicalEdges::symmetric(8.0, 6.0))
            .spacing(px(4.0));

        if self.color == ToolbarColor::Standard {
            toolbar = toolbar.colors(ToolbarColors {
                container: Some(tokens.surface_container_high),
                content: Some(tokens.on_surface),
                selected_container: Some(tokens.secondary_container),
                selected_content: Some(tokens.on_secondary_container),
            });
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
            .bottom(self.bottom_offset)
            .flex()
            .flex_row()
            .justify_center()
            .px(px(14.0))
            .child(
                div()
                    .flex_none()
                    .rounded_full()
                    .border_1()
                    .border_color(tokens.outline_variant.opacity(0.45))
                    .occlude()
                    .child(toolbar),
            )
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
        let tokens = theme_tokens(cx);
        let (bg, fg, dot) = match self.tone {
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
        };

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

/// Serene Editorial Sanctuary empty state: tonal `68px` icon vessel + crisp neutral tagline
/// (zero explanatory micro-prose) + optional distinct action button.
#[derive(IntoElement)]
pub struct EmptyCanvas {
    title: SharedString,
    icon: Option<AnyElement>,
    action: Option<AnyElement>,
}

impl EmptyCanvas {
    /// Creates an [`EmptyCanvas`] with a concise neutral state title.
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            icon: None,
            action: None,
        }
    }

    /// Places a non-interactive icon inside the `68px` rounded tonal vessel (`surface_container_low`).
    pub fn icon(mut self, icon: impl IntoElement) -> Self {
        self.icon = Some(icon.into_any_element());
        self
    }

    /// Attaches a real primary or tonal action button beneath the state title.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyCanvas {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mut root = div()
            .w_full()
            .py(px(56.0))
            .px(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(18.0));

        if let Some(icon) = self.icon {
            root = root.child(
                div()
                    .size(px(68.0))
                    .rounded(px(24.0))
                    .bg(tokens.surface_container_low)
                    .text_color(tokens.primary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            );
        }

        root = root.child(
            Text::title_large(self.title)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        );

        if let Some(action) = self.action {
            root = root.child(div().pt(px(2.0)).child(action));
        }

        root
    }
}
