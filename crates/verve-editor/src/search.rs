//! Material Design 3 Find & Replace top bar for [`crate::CodeEditor`].

use std::ops::Range;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Empty, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled, Subscription, WeakEntity,
    Window, div, px,
};
use gpui_base::input::{
    EditorState, Enter, Escape, IndentInline, InputEvent, OutdentInline, Replace, Rope,
    SearchSession,
};
use gpui_material::theme::CornerShape;
use gpui_material::{
    Button, ControlSize, IconButton, IconToggleButton, TextField, TextFieldColorOverrides,
    TextFieldColors, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::theme_tokens;

use crate::labels::{EditorLabels, editor_labels};
use crate::theme::symbol_icon;

const SEARCH_PANEL_KEY_CONTEXT: &str = "VerveEditorSearchPanel";

/// Material Design 3 search-and-replace bar synchronized with [`EditorState::search_session`].
pub(crate) struct SearchPanel {
    editor: WeakEntity<EditorState>,
    search_input: Entity<TextFieldState>,
    replace_input: Entity<TextFieldState>,
    synced_placeholders: (SharedString, SharedString),
    session: SearchSession,
    _subscriptions: Vec<Subscription>,
}

impl SearchPanel {
    pub(crate) fn new(
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let labels = editor_labels(cx);
        let find_placeholder = labels.find.clone();
        let replace_placeholder = labels.replace.clone();
        let search_input =
            cx.new(|cx| TextFieldState::new(window, cx).placeholder(find_placeholder.clone()));
        let replace_input =
            cx.new(|cx| TextFieldState::new(window, cx).placeholder(replace_placeholder.clone()));

        cx.new(|cx| {
            let _subscriptions =
                vec![
                    cx.subscribe(&search_input, |this: &mut Self, _, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            this.update_search_query(None, cx);
                        }
                    }),
                ];

            Self {
                editor: editor.downgrade(),
                search_input,
                replace_input,
                synced_placeholders: (find_placeholder, replace_placeholder),
                session: SearchSession::default(),
                _subscriptions,
            }
        })
    }

    pub(crate) fn replace_mode(&self) -> bool {
        self.session.replace_mode
    }

    pub(crate) fn sync_session(&mut self, session: &SearchSession) {
        self.session = session.clone();
    }

    pub(crate) fn query(&self, cx: &App) -> SharedString {
        self.search_input.read(cx).value()
    }

    pub(crate) fn show_with_focus(
        &mut self,
        selected_text: &Rope,
        replace_mode: bool,
        visible_range_offset: Option<Range<usize>>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.open = true;
        self.session.replace_mode = replace_mode;
        if focus {
            self.search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }

        self.search_input.update(cx, |input, cx| {
            if selected_text.len() > 0 {
                input.set_value(selected_text.to_string(), window, cx);
            }
            input.select_all(window, cx);
        });

        self.update_search_query(visible_range_offset, cx);
    }

    pub(crate) fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_with_focus(true, window, cx);
    }

    pub(crate) fn hide_with_focus(
        &mut self,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.open = false;
        let _ = self.editor.update(cx, |state, cx| {
            state.close_search(cx);
            if focus_editor {
                state.focus(window, cx);
            }
        });
        cx.notify();
    }

    fn update_search_query(
        &mut self,
        visible_range_offset: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let query = self.search_input.read(cx).value();
        let editor = self.editor.clone();
        let _ = editor.update(cx, |state, cx| {
            state.set_search_query(query.clone(), self.session.case_insensitive, cx);
        });
        if let Ok(session) = editor.read_with(cx, |state, _| state.search_session().clone()) {
            self.session = session;
        }
        if let Some(visible_range_offset) = visible_range_offset {
            self.session
                .matcher
                .update_cursor_by_offset(visible_range_offset.start);
        }
        cx.notify();
    }

    fn replaceable(&self, cx: &App) -> bool {
        self.editor
            .read_with(cx, |editor, _| editor.is_replaceable())
            .unwrap_or(false)
    }

    fn on_action_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            self.prev(window, cx);
        } else {
            self.next(window, cx);
        }
    }

    fn on_action_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.hide(window, cx);
    }

    fn on_action_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus(window, cx);
    }

    fn on_action_tab_prev(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_focus(window, cx);
    }

    fn on_action_replace(&mut self, _: &Replace, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_replace_mode(window, cx);
    }

    fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.replace_mode || !self.replaceable(cx) {
            return;
        }
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        let next_focus = if search_focus.is_focused(window) {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            search_focus
        };
        next_focus.focus(window, cx);
    }

    fn toggle_replace_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            return;
        }
        self.session.replace_mode = !self.session.replace_mode;
        let replace_mode = self.session.replace_mode;
        let _ = self.editor.update(cx, |state, cx| {
            state.set_search_replace_mode(replace_mode, cx);
        });
        let target = if self.session.replace_mode {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            self.search_input.read(cx).focus_handle(cx)
        };
        target.focus(window, cx);
        cx.notify();
    }

    fn prev(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let _ = self.editor.update(cx, |state, cx| {
            let _ = state.previous_search_match(cx);
        });
    }

    fn next(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let _ = self.editor.update(cx, |state, cx| {
            let _ = state.next_search_match(cx);
        });
    }

    pub(crate) fn replace_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.session.replace_mode = false;
            cx.notify();
            return;
        }
        let replacement = self.replace_input.read(cx).value();
        let _ = self.editor.update(cx, |state, cx| {
            let _ = state.replace_current_search_match(&replacement, window, cx);
        });
    }

    pub(crate) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.session.replace_mode = false;
            cx.notify();
            return;
        }
        let replacement = self.replace_input.read(cx).value();
        let _ = self.editor.update(cx, |state, cx| {
            let _ = state.replace_all_search_matches(&replacement, window, cx);
        });
    }
}

impl Focusable for SearchPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.read(cx).focus_handle(cx)
    }
}

impl Render for SearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.session.open {
            return Empty.into_any_element();
        }

        let labels: EditorLabels = editor_labels(cx);
        if self.synced_placeholders.0 != labels.find || self.synced_placeholders.1 != labels.replace
        {
            self.synced_placeholders = (labels.find.clone(), labels.replace.clone());
            self.search_input.update(cx, |input, cx| {
                input.set_placeholder(labels.find.clone(), window, cx);
            });
            self.replace_input.update(cx, |input, cx| {
                input.set_placeholder(labels.replace.clone(), window, cx);
            });
        }

        let tokens = theme_tokens(cx);
        let has_matches = !self.session.matcher.is_empty();
        let allow_replace = self.replaceable(cx);
        if !allow_replace {
            self.session.replace_mode = false;
        }
        let match_label = if has_matches {
            self.session.matcher.label()
        } else {
            "0".to_string()
        };

        let weak_panel = cx.weak_entity();
        let tonal_colors = TextFieldColors {
            unfocused: TextFieldColorOverrides {
                container: Some(tokens.surface_container_high),
                indicator: Some(gpui::transparent_black()),
                ..Default::default()
            },
            focused: TextFieldColorOverrides {
                container: Some(tokens.surface_container_highest),
                indicator: Some(gpui::transparent_black()),
                ..Default::default()
            },
            invalid: TextFieldColorOverrides {
                container: Some(tokens.error_container),
                indicator: Some(gpui::transparent_black()),
                ..Default::default()
            },
            disabled: TextFieldColorOverrides {
                container: Some(tokens.surface_container),
                indicator: Some(gpui::transparent_black()),
                ..Default::default()
            },
            hovered_indicator: Some(gpui::transparent_black()),
        };

        div()
            .id("verve-editor-search-panel")
            .occlude()
            .track_focus(&self.focus_handle(cx))
            .key_context(SEARCH_PANEL_KEY_CONTEXT)
            .on_action(cx.listener(Self::on_action_enter))
            .on_action(cx.listener(Self::on_action_escape))
            .on_action(cx.listener(Self::on_action_tab))
            .on_action(cx.listener(Self::on_action_tab_prev))
            .on_action(cx.listener(Self::on_action_replace))
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(8.0))
            .bg(tokens.surface_container)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div().flex_1().min_w(px(110.0)).child(
                            TextField::filled(
                                "verve-editor-search-input",
                                labels.find.clone(),
                                &self.search_input,
                            )
                            .show_label(false)
                            .shape(CornerShape::Full)
                            .indicator_width(px(0.0), px(0.0))
                            .colors(tonal_colors)
                            .min_height(px(34.0))
                            .trailing(
                                IconToggleButton::standard(
                                    "verve-editor-case-toggle",
                                    labels.match_case.clone(),
                                    symbol_icon(Symbol::MATCH_CASE),
                                    !self.session.case_insensitive,
                                )
                                .size(ControlSize::ExtraSmall)
                                .on_change({
                                    let panel = weak_panel.clone();
                                    move |case_sensitive, _window, cx| {
                                        let _ = panel.update(cx, |this, cx| {
                                            this.session.case_insensitive = !case_sensitive;
                                            this.update_search_query(None, cx);
                                        });
                                    }
                                }),
                            ),
                        ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(tokens.surface_container_high)
                            .text_xs()
                            .text_color(if has_matches {
                                tokens.on_surface
                            } else {
                                tokens.on_surface_variant
                            })
                            .child(match_label),
                    )
                    .child(
                        IconButton::standard(
                            "verve-editor-search-prev",
                            labels.previous_match.clone(),
                            symbol_icon(Symbol::KEYBOARD_ARROW_UP),
                        )
                        .size(ControlSize::ExtraSmall)
                        .disabled(!has_matches)
                        .on_activate({
                            let panel = weak_panel.clone();
                            move |window, cx| {
                                let _ = panel.update(cx, |this, cx| this.prev(window, cx));
                            }
                        }),
                    )
                    .child(
                        IconButton::standard(
                            "verve-editor-search-next",
                            labels.next_match.clone(),
                            symbol_icon(Symbol::KEYBOARD_ARROW_DOWN),
                        )
                        .size(ControlSize::ExtraSmall)
                        .disabled(!has_matches)
                        .on_activate({
                            let panel = weak_panel.clone();
                            move |window, cx| {
                                let _ = panel.update(cx, |this, cx| this.next(window, cx));
                            }
                        }),
                    )
                    .when(allow_replace, |this| {
                        this.child(
                            IconToggleButton::standard(
                                "verve-editor-toggle-replace",
                                labels.toggle_replace.clone(),
                                symbol_icon(Symbol::FIND_REPLACE),
                                self.session.replace_mode,
                            )
                            .size(ControlSize::ExtraSmall)
                            .on_change({
                                let panel = weak_panel.clone();
                                move |_, window, cx| {
                                    let _ = panel.update(cx, |this, cx| {
                                        this.toggle_replace_mode(window, cx)
                                    });
                                }
                            }),
                        )
                    })
                    .child(
                        IconButton::standard(
                            "verve-editor-search-close",
                            labels.close_search.clone(),
                            symbol_icon(Symbol::CLOSE),
                        )
                        .size(ControlSize::ExtraSmall)
                        .on_activate({
                            let panel = weak_panel.clone();
                            move |window, cx| {
                                let _ = panel.update(cx, |this, cx| this.hide(window, cx));
                            }
                        }),
                    ),
            )
            .when(self.session.replace_mode && allow_replace, |this| {
                this.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div().flex_1().min_w(px(110.0)).child(
                                TextField::filled(
                                    "verve-editor-replace-input",
                                    labels.replace.clone(),
                                    &self.replace_input,
                                )
                                .show_label(false)
                                .shape(CornerShape::Full)
                                .indicator_width(px(0.0), px(0.0))
                                .colors(tonal_colors)
                                .min_height(px(34.0)),
                            ),
                        )
                        .child(
                            Button::tonal("verve-editor-replace-one", labels.replace_one.clone())
                                .size(ControlSize::ExtraSmall)
                                .disabled(!has_matches)
                                .on_activate({
                                    let panel = weak_panel.clone();
                                    move |window, cx| {
                                        let _ = panel
                                            .update(cx, |this, cx| this.replace_next(window, cx));
                                    }
                                }),
                        )
                        .child(
                            Button::outlined(
                                "verve-editor-replace-all",
                                labels.replace_all.clone(),
                            )
                            .size(ControlSize::ExtraSmall)
                            .disabled(!has_matches)
                            .on_activate({
                                let panel = weak_panel.clone();
                                move |window, cx| {
                                    let _ =
                                        panel.update(cx, |this, cx| this.replace_all(window, cx));
                                }
                            }),
                        ),
                )
            })
            .into_any_element()
    }
}
