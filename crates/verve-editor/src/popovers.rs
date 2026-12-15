//! Material Design 3 caret-anchored completion menu and range-anchored diagnostic popover.

use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Action, AnyElement, App, AppContext as _, AvailableSpace, Bounds, Context, Element, ElementId,
    Empty, Entity, FontWeight, GlobalElementId, HighlightStyle, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Render, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement as _, Style, Styled, StyledText, WeakEntity, Window, deferred, div,
    point, px,
};
use gpui_base::POPUP_PRIORITY;
use gpui_base::input::{
    CompletionHighlighter, DiagnosticEntry, DiagnosticSeverity, EditorState, Enter, Escape,
    MoveDown, MoveUp, PrepaintCaretGeometry, highlight_prefix,
};
use gpui_material::foundation::elevation_shadows;
use gpui_material::theme::ColorRole;
use gpui_material::{Scrollbar, material_theme};
use lsp_types::{CompletionItem, CompletionItemKind};
use verve_ui_kit::{ThemeTokens, role_color, theme_tokens};

const CARET_GAP: Pixels = px(4.0);
const MAX_MENU_HEIGHT: Pixels = px(240.0);
const LEVEL_3_ELEVATION_DP: f32 = 6.0;

fn caret_popup_anchor(geometry: PrepaintCaretGeometry) -> Point<Pixels> {
    Point::new(
        geometry.cursor_bounds().origin.x - CARET_GAP,
        caret_top(geometry) + geometry.line_height() + CARET_GAP,
    )
}

fn caret_top(geometry: PrepaintCaretGeometry) -> Pixels {
    geometry.cursor_bounds().origin.y + geometry.scroll_offset().y
}

fn fit_popup_origin(
    anchor: Point<Pixels>,
    popup_size: Size<Pixels>,
    geometry: PrepaintCaretGeometry,
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let space_below = viewport.height - anchor.y;
    let space_above = caret_top(geometry) - CARET_GAP;
    let y = if popup_size.height <= space_below || space_above <= space_below {
        anchor.y
    } else {
        (space_above - popup_size.height).max(px(4.0))
    };
    let x = anchor
        .x
        .min((viewport.width - popup_size.width - px(8.0)).max(px(4.0)))
        .max(px(4.0));
    Point::new(x, y)
}

type CaretPopupBuilder = Box<dyn Fn(Point<Pixels>, &mut Window, &mut App) -> AnyElement>;

/// Caret-anchored deferred popup positioned from the editor's current-frame prepaint geometry.
struct CaretAnchoredPopup {
    editor: WeakEntity<EditorState>,
    build: CaretPopupBuilder,
    content: Option<AnyElement>,
}

impl CaretAnchoredPopup {
    fn new(
        editor: WeakEntity<EditorState>,
        build: impl Fn(Point<Pixels>, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            editor,
            build: Box::new(build),
            content: None,
        }
    }
}

impl Element for CaretAnchoredPopup {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = window.request_layout(Style::default(), [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(geometry) = editor.read(cx).prepaint_caret_geometry() else {
            return;
        };
        let anchor = caret_popup_anchor(geometry);
        let mut content = (self.build)(anchor, window, cx);
        let viewport = window.viewport_size();
        let size = content.layout_as_root(
            Size {
                width: AvailableSpace::Definite(viewport.width),
                height: AvailableSpace::Definite(viewport.height),
            },
            window,
            cx,
        );
        let origin = fit_popup_origin(anchor, size, geometry, viewport);
        content.prepaint_at(origin, window, cx);
        self.content = Some(content);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(content) = self.content.as_mut() {
            content.paint(window, cx);
        }
    }
}

fn retained_highlight_ranges(
    label: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = ranges
        .into_iter()
        .filter(|range| {
            range.start < range.end
                && range.end <= label.len()
                && label.is_char_boundary(range.start)
                && label.is_char_boundary(range.end)
        })
        .collect();
    ranges.sort_by_key(|range| range.start);

    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
            continue;
        }
        merged.push(range);
    }
    merged
}

fn completion_kind_badge(
    kind: Option<CompletionItemKind>,
    tokens: &ThemeTokens,
) -> (&'static str, gpui::Hsla, gpui::Hsla) {
    match kind {
        Some(CompletionItemKind::PROPERTY | CompletionItemKind::FIELD) => {
            ("P", tokens.primary_container, tokens.on_primary_container)
        }
        Some(CompletionItemKind::KEYWORD) => {
            ("K", tokens.tertiary_container, tokens.on_tertiary_container)
        }
        Some(CompletionItemKind::METHOD | CompletionItemKind::FUNCTION) => (
            "F",
            tokens.secondary_container,
            tokens.on_secondary_container,
        ),
        Some(CompletionItemKind::SNIPPET) => {
            ("S", tokens.tertiary_container, tokens.on_tertiary_container)
        }
        Some(CompletionItemKind::MODULE) => {
            ("M", tokens.primary_container, tokens.on_primary_container)
        }
        Some(CompletionItemKind::ENUM_MEMBER | CompletionItemKind::VALUE) => (
            "V",
            tokens.secondary_container,
            tokens.on_secondary_container,
        ),
        _ => ("T", tokens.surface_container, tokens.on_surface_variant),
    }
}

/// Material Design 3 caret-anchored completion popup menu.
pub(crate) struct CompletionMenu {
    offset: usize,
    editor: WeakEntity<EditorState>,
    items: Vec<CompletionItem>,
    selected_ix: usize,
    open: bool,
    trigger_start_offset: Option<usize>,
    query: SharedString,
    highlight: Rc<CompletionHighlighter>,
    scroll_handle: ScrollHandle,
}

impl CompletionMenu {
    pub(crate) fn new(editor: Entity<EditorState>, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            offset: 0,
            editor: editor.downgrade(),
            items: Vec::new(),
            selected_ix: 0,
            open: false,
            trigger_start_offset: None,
            query: SharedString::default(),
            highlight: Rc::new(highlight_prefix),
            scroll_handle: ScrollHandle::new(),
        })
    }

    pub(crate) fn set_highlight(
        &mut self,
        highlight: Rc<CompletionHighlighter>,
        cx: &mut Context<Self>,
    ) {
        if !Rc::ptr_eq(&self.highlight, &highlight) {
            self.highlight = highlight;
            cx.notify();
        }
    }

    pub(crate) fn update_query(&mut self, start_offset: usize, query: impl Into<SharedString>) {
        if self.trigger_start_offset.is_none() {
            self.trigger_start_offset = Some(start_offset);
        }
        self.query = query.into();
    }

    pub(crate) fn show(
        &mut self,
        offset: usize,
        items: Vec<CompletionItem>,
        cx: &mut Context<Self>,
    ) {
        self.offset = offset;
        self.items = items;
        self.selected_ix = 0;
        self.open = !self.items.is_empty();
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
    }

    pub(crate) fn hide(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.trigger_start_offset = None;
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.hide(cx);
        let editor = self.editor.clone();
        cx.spawn(async move |_, cx| {
            let _ = editor.update(cx, |editor, cx| editor.dismiss_completion_overlay(cx));
        })
        .detach();
    }

    fn select_item(&mut self, item: &CompletionItem, window: &mut Window, cx: &mut Context<Self>) {
        let item = item.clone();
        let range = self.trigger_start_offset.unwrap_or(self.offset)..self.offset;
        let editor = self.editor.clone();

        cx.spawn_in(window, async move |_, cx| {
            editor.update_in(cx, |editor, window, cx| {
                editor.insert_completion(&item, range, window, cx);
            })
        })
        .detach();

        self.dismiss(cx);
    }

    pub(crate) fn handle_action(
        &mut self,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open || self.items.is_empty() {
            return false;
        }

        if Enter::is_primary(&*action) {
            if let Some(item) = self.items.get(self.selected_ix).cloned() {
                self.select_item(&item, window, cx);
            }
            true
        } else if action.partial_eq(&Escape) {
            self.dismiss(cx);
            true
        } else if action.partial_eq(&MoveUp) {
            let len = self.items.len();
            self.selected_ix = if self.selected_ix == 0 {
                len - 1
            } else {
                self.selected_ix - 1
            };
            self.scroll_handle.scroll_to_item(self.selected_ix);
            cx.notify();
            true
        } else if action.partial_eq(&MoveDown) {
            self.selected_ix = (self.selected_ix + 1) % self.items.len();
            self.scroll_handle.scroll_to_item(self.selected_ix);
            cx.notify();
            true
        } else {
            false
        }
    }
}

impl Render for CompletionMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open || self.items.is_empty() {
            return Empty.into_any_element();
        }
        let Some(editor) = self.editor.upgrade() else {
            return Empty.into_any_element();
        };

        let configured_max = editor
            .read(cx)
            .lsp()
            .completion_menu
            .max_width
            .max(px(340.0));
        let items = self.items.clone();
        let selected_ix = self.selected_ix;
        let query = self.query.clone();
        let highlight = self.highlight.clone();
        let scroll_handle = self.scroll_handle.clone();
        let menu = cx.weak_entity();

        deferred(CaretAnchoredPopup::new(
            self.editor.clone(),
            move |anchor, window, cx| {
                let tokens = theme_tokens(cx);
                let shadow_color = role_color(material_theme(cx), ColorRole::Shadow);
                let max_width =
                    configured_max.min((window.bounds().size.width - anchor.x).max(px(220.0)));

                div()
                    .id("verve-editor-completion-menu")
                    .occlude()
                    .flex_none()
                    .min_w(px(240.0))
                    .max_w(max_width)
                    .rounded(px(16.0))
                    .bg(tokens.surface_container_high)
                    .shadow(elevation_shadows(LEVEL_3_ELEVATION_DP, 1.0, shadow_color))
                    .p(px(4.0))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .child(
                                div()
                                    .id("verve-editor-completion-scroll")
                                    .max_h(MAX_MENU_HEIGHT)
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll_handle)
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .children(items.iter().enumerate().map(|(ix, item)| {
                                        let is_selected = ix == selected_ix;
                                        let (badge_text, badge_bg, badge_fg) =
                                            completion_kind_badge(item.kind, &tokens);
                                        let highlights = retained_highlight_ranges(
                                            &item.label,
                                            (highlight)(query.as_ref(), item),
                                        )
                                        .into_iter()
                                        .map(|range| {
                                            (
                                                range,
                                                HighlightStyle {
                                                    color: Some(tokens.primary),
                                                    font_weight: Some(FontWeight::SEMIBOLD),
                                                    ..Default::default()
                                                },
                                            )
                                        })
                                        .collect::<Vec<_>>();

                                        let item_clone = item.clone();
                                        let menu_for_click = menu.clone();
                                        div()
                                            .id(("verve-editor-completion-row", ix))
                                            .w_full()
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .rounded(px(8.0))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .cursor_pointer()
                                            .when(is_selected, |this| {
                                                this.bg(tokens.secondary_container)
                                                    .text_color(tokens.on_secondary_container)
                                            })
                                            .when(!is_selected, |this| {
                                                this.text_color(tokens.on_surface)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                move |_, window, cx| {
                                                    if let Some(menu) = menu_for_click.upgrade() {
                                                        menu.update(cx, |this, cx| {
                                                            this.selected_ix = ix;
                                                            this.select_item(
                                                                &item_clone,
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                },
                                            )
                                            .child(
                                                div()
                                                    .w(px(18.0))
                                                    .h(px(18.0))
                                                    .flex_none()
                                                    .rounded(px(5.0))
                                                    .bg(badge_bg)
                                                    .text_color(badge_fg)
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(badge_text),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(10.0))
                                                    .text_sm()
                                                    .child(
                                                        StyledText::new(item.label.clone())
                                                            .with_highlights(highlights),
                                                    )
                                                    .when_some(
                                                        item.detail.as_ref(),
                                                        |this, detail| {
                                                            this.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(if is_selected {
                                                                        tokens
                                                                            .on_secondary_container
                                                                            .opacity(0.8)
                                                                    } else {
                                                                        tokens.on_surface_variant
                                                                    })
                                                                    .truncate()
                                                                    .child(detail.clone()),
                                                            )
                                                        },
                                                    ),
                                            )
                                    })),
                            )
                            .child(Scrollbar::vertical(
                                "verve-editor-completion-scrollbar",
                                &scroll_handle,
                            )),
                    )
                    .on_mouse_down_out({
                        let menu = menu.clone();
                        move |_, _, cx| {
                            if let Some(menu) = menu.upgrade() {
                                menu.update(cx, |this, cx| this.dismiss(cx));
                            }
                        }
                    })
                    .into_any_element()
            },
        ))
        .with_priority(POPUP_PRIORITY)
        .into_any_element()
    }
}

/// Material Design 3 range-anchored diagnostic hover/click popover.
pub(crate) struct DiagnosticPopover {
    editor: WeakEntity<EditorState>,
    diagnostic: Rc<DiagnosticEntry>,
}

impl DiagnosticPopover {
    pub(crate) fn new(
        diagnostic: &DiagnosticEntry,
        editor: Entity<EditorState>,
        cx: &mut App,
    ) -> Entity<Self> {
        let diagnostic = Rc::new(diagnostic.clone());
        cx.new(|_| Self {
            editor: editor.downgrade(),
            diagnostic,
        })
    }
}

impl Render for DiagnosticPopover {
    fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let Some(editor) = self.editor.upgrade() else {
            return Empty.into_any_element();
        };
        let diagnostic = self.diagnostic.clone();
        RangeAnchoredDiagnosticCard {
            id: ElementId::Name("verve-editor-diagnostic-popover".into()),
            editor,
            diagnostic,
        }
        .into_any_element()
    }
}

fn severity_presentation(
    severity: DiagnosticSeverity,
    labels: &crate::labels::EditorLabels,
    tokens: &ThemeTokens,
) -> (SharedString, gpui::Hsla, gpui::Hsla) {
    match severity {
        DiagnosticSeverity::Error => (
            labels.severity_error.clone(),
            tokens.error_container,
            tokens.on_error_container,
        ),
        DiagnosticSeverity::Warning => (
            labels.severity_warning.clone(),
            tokens.warning_container,
            tokens.on_warning_container,
        ),
        DiagnosticSeverity::Info => (
            labels.severity_info.clone(),
            tokens.primary_container,
            tokens.on_primary_container,
        ),
        DiagnosticSeverity::Hint => (
            labels.severity_hint.clone(),
            tokens.secondary_container,
            tokens.on_secondary_container,
        ),
    }
}

struct RangeAnchoredDiagnosticCard {
    id: ElementId,
    editor: Entity<EditorState>,
    diagnostic: Rc<DiagnosticEntry>,
}

struct DiagnosticCardLayout {
    bounds: Bounds<Pixels>,
    element: Option<AnyElement>,
}

impl Element for RangeAnchoredDiagnosticCard {
    type RequestLayoutState = DiagnosticCardLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let trigger_bounds = self.editor.read(cx).range_to_bounds(&self.diagnostic.range);
        let Some(trigger_bounds) = trigger_bounds else {
            return (
                div().into_any_element().request_layout(window, cx),
                DiagnosticCardLayout {
                    bounds: Bounds::default(),
                    element: None,
                },
            );
        };

        let tokens = theme_tokens(cx);
        let labels = crate::labels::editor_labels(cx);
        let shadow_color = role_color(material_theme(cx), ColorRole::Shadow);
        let (label, badge_bg, badge_fg) =
            severity_presentation(self.diagnostic.severity, &labels, &tokens);
        let source = self.diagnostic.source.clone();
        let message = self.diagnostic.message.clone();

        let inset = px(8.0);
        let viewport = window.bounds().size;
        let max_width = px(380.0).min((viewport.width - inset * 2.0).max(px(160.0)));
        let top_space = (trigger_bounds.top() - inset).max(px(0.0));

        let mut popover = deferred(
            div()
                .id("verve-editor-diagnostic-card")
                .occlude()
                .flex_none()
                .max_w(max_width)
                .p(px(12.0))
                .rounded(px(16.0))
                .bg(tokens.surface_container_high)
                .shadow(elevation_shadows(LEVEL_3_ELEVATION_DP, 1.0, shadow_color))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(badge_bg)
                                .text_color(badge_fg)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(label),
                        )
                        .when_some(source, |this, src| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(tokens.on_surface_variant)
                                    .child(src),
                            )
                        }),
                )
                .child(div().text_sm().text_color(tokens.on_surface).child(message)),
        )
        .with_priority(POPUP_PRIORITY)
        .into_any_element();

        let popover_size = popover.layout_as_root(AvailableSpace::min_size(), window, cx);
        let y = if popover_size.height + CARET_GAP <= top_space {
            trigger_bounds.top() - popover_size.height - CARET_GAP
        } else {
            trigger_bounds.bottom() + CARET_GAP
        };
        let pos = point(
            trigger_bounds
                .left()
                .min((viewport.width - inset - popover_size.width).max(inset))
                .max(inset),
            y.min((viewport.height - inset - popover_size.height).max(inset))
                .max(inset),
        );

        let mut empty = div().into_any_element();
        let layout_id = empty.request_layout(window, cx);
        (
            layout_id,
            DiagnosticCardLayout {
                bounds: Bounds {
                    origin: pos,
                    size: popover_size,
                },
                element: Some(popover),
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bounds = request_layout.bounds;
        let Some(popover) = request_layout.element.as_mut() else {
            return;
        };
        window.with_absolute_element_offset(bounds.origin, |window| {
            popover.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bounds = request_layout.bounds;
        let Some(popover) = request_layout.element.as_mut() else {
            return;
        };
        popover.paint(window, cx);

        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, _, _, cx| {
            if !bounds.contains(&event.position) {
                editor.update(cx, |editor, cx| {
                    editor.clear_diagnostic_popover(cx);
                });
            }
        });

        let editor = self.editor.clone();
        let trigger_bounds = self
            .editor
            .read(cx)
            .range_to_bounds(&self.diagnostic.range)
            .unwrap_or(bounds);
        let keep_open = trigger_bounds.union(&bounds);
        window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
            if !keep_open.contains(&event.position) {
                editor.update(cx, |editor, cx| {
                    editor.clear_diagnostic_popover(cx);
                });
            }
        });
    }
}
