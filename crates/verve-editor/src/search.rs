//! Material Design 3 Find & Replace top bar for [`crate::CodeEditor`].

use std::ops::Range;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Empty, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled, Subscription, Task, WeakEntity,
    Window, div, px,
};
use gpui_base::input::{
    EditorState, Enter, Escape, IndentInline, InputEvent, OutdentInline, Replace, Rope,
    RopeExt as _, SearchSession,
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

/// Byte threshold above which live search-as-you-type queries are debounced (`128 KiB`).
pub(crate) const SEARCH_DEBOUNCE_MAX_BYTES: usize = 128 * 1024;

/// Line-count threshold above which live search-as-you-type queries are debounced (`2,000` lines).
pub(crate) const SEARCH_DEBOUNCE_MAX_LINES: usize = 2_000;

/// Debounce delay applied to live search-as-you-type updates on large documents.
pub(crate) const SEARCH_DEBOUNCE_DELAY: Duration = Duration::from_millis(180);

/// Material Design 3 search-and-replace bar synchronized with [`EditorState::search_session`].
pub(crate) struct SearchPanel {
    editor: WeakEntity<EditorState>,
    search_input: Entity<TextFieldState>,
    replace_input: Entity<TextFieldState>,
    synced_placeholders: (SharedString, SharedString),
    session: SearchSession,
    pending_search_task: Option<Task<()>>,
    last_dispatched_query: Option<SharedString>,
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
                            this.on_search_input_change(cx);
                        }
                    }),
                ];

            Self {
                editor: editor.downgrade(),
                search_input,
                replace_input,
                synced_placeholders: (find_placeholder, replace_placeholder),
                session: SearchSession::default(),
                pending_search_task: None,
                last_dispatched_query: None,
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

    /// Returns `true` if `session_query` matches the panel's current input or the most recent
    /// query dispatched by this panel (avoiding clobbering newer debounced keystrokes on render).
    pub(crate) fn is_query_echo(&self, session_query: &str, cx: &App) -> bool {
        self.search_input.read(cx).value().as_ref() == session_query
            || self
                .last_dispatched_query
                .as_deref()
                .is_some_and(|dispatched| dispatched == session_query)
    }

    fn should_debounce_search(&self, cx: &App) -> bool {
        self.editor
            .read_with(cx, |state, _| {
                let rope = state.text();
                rope.len() > SEARCH_DEBOUNCE_MAX_BYTES
                    || rope.lines_len() > SEARCH_DEBOUNCE_MAX_LINES
            })
            .unwrap_or(false)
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
        self.pending_search_task = None;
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

        self.apply_search_query(visible_range_offset, cx);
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
        self.pending_search_task = None;
        self.session.open = false;
        let _ = self.editor.update(cx, |state, cx| {
            state.close_search(cx);
            if focus_editor {
                state.focus(window, cx);
            }
        });
        cx.notify();
    }

    fn on_search_input_change(&mut self, cx: &mut Context<Self>) {
        if !self.session.open {
            self.pending_search_task = None;
            return;
        }
        let query = self.search_input.read(cx).value();
        if query.is_empty() || !self.should_debounce_search(cx) {
            self.apply_search_query(None, cx);
            return;
        }

        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE_DELAY).await;
            let _ = this.update(cx, |panel, cx| {
                panel.pending_search_task = None;
                let editor_open = panel
                    .editor
                    .read_with(cx, |state, _| state.search_session().open)
                    .unwrap_or(false);
                if panel.session.open && editor_open {
                    panel.apply_search_query(None, cx);
                }
            });
        });
        self.pending_search_task = Some(task);
        cx.notify();
    }

    fn flush_pending_search(&mut self, cx: &mut Context<Self>) {
        if self.pending_search_task.take().is_some() {
            self.apply_search_query(None, cx);
        }
    }

    fn apply_search_query(
        &mut self,
        visible_range_offset: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        self.pending_search_task = None;
        let query = self.search_input.read(cx).value();
        self.last_dispatched_query = Some(query.clone());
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
        self.flush_pending_search(cx);
        let _ = self.editor.update(cx, |state, cx| {
            let _ = state.previous_search_match(cx);
        });
    }

    fn next(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_search(cx);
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
        self.flush_pending_search(cx);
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
        self.flush_pending_search(cx);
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
        let can_navigate = has_matches || self.pending_search_task.is_some();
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
                                            this.apply_search_query(None, cx);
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
                        .disabled(!can_navigate)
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
                        .disabled(!can_navigate)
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

#[cfg(test)]
mod tests {
    use gpui::{EntityInputHandler as _, TestAppContext};
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

    use super::*;
    use crate::{EditorLanguage, create_editor_state, init};

    struct SearchTestHarness {
        editor: Entity<EditorState>,
        panel: Entity<SearchPanel>,
    }

    impl Render for SearchTestHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.panel.clone())
        }
    }

    fn init_search_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let theme = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            init_ui_kit(theme, cx);
            cx.set_reduce_motion(true);
            init(cx);
        });
    }

    fn build_large_line_yaml(lines: usize) -> String {
        let mut out = String::with_capacity(lines * 42);
        out.push_str("rules:\n");
        for i in 0..lines {
            if i == 10 || i == lines - 10 {
                out.push_str(&format!("  - DOMAIN,needle-{i}.example.com,PROXY\n"));
            } else {
                out.push_str(&format!(
                    "  - DOMAIN-SUFFIX,item-{i:05}.example.com,DIRECT\n"
                ));
            }
        }
        out
    }

    #[gpui::test]
    fn small_document_search_updates_immediately_on_change(cx: &mut TestAppContext) {
        init_search_test_app(cx);
        let content = "mode: rule\nrules:\n  - DOMAIN,rule.example,DIRECT\n";

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = create_editor_state(EditorLanguage::Yaml, content, false, window, cx);
            editor.update(cx, |s, cx| s.open_search(false, cx));
            let panel = SearchPanel::new(editor.clone(), window, cx);
            panel.update(cx, |p, cx| {
                p.show_with_focus(&Rope::from(""), false, None, false, window, cx);
            });
            SearchTestHarness { editor, panel }
        });

        let (editor, panel) = view.read_with(vcx, |h, _| (h.editor.clone(), h.panel.clone()));
        let search_input = panel.read_with(vcx, |p, _| p.search_input.clone());

        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "rule", window, cx);
            });
        });

        // No clock advance needed for small files: search executes synchronously.
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_none());
            let session = editor.read(cx).search_session();
            assert_eq!(session.query, "rule");
            assert_eq!(session.matcher.len(), 3);
        });
    }

    #[gpui::test]
    fn large_document_debounces_typing_and_cancels_intermediate_timers(cx: &mut TestAppContext) {
        init_search_test_app(cx);
        let content = build_large_line_yaml(SEARCH_DEBOUNCE_MAX_LINES + 50);

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = create_editor_state(EditorLanguage::Yaml, content, false, window, cx);
            editor.update(cx, |s, cx| s.open_search(false, cx));
            let panel = SearchPanel::new(editor.clone(), window, cx);
            panel.update(cx, |p, cx| {
                p.show_with_focus(&Rope::from(""), false, None, false, window, cx);
            });
            SearchTestHarness { editor, panel }
        });

        let (editor, panel) = view.read_with(vcx, |h, _| (h.editor.clone(), h.panel.clone()));
        let search_input = panel.read_with(vcx, |p, _| p.search_input.clone());

        // First keystroke schedules a debounced search without running immediately.
        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "nee", window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_some());
            assert_eq!(editor.read(cx).search_session().query, "");
        });

        // Advance partway through the debounce window, then type more characters.
        vcx.background_executor
            .advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert_eq!(editor.read(cx).search_session().query, "");
        });

        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "dle", window, cx);
            });
        });

        // Advancing another 100ms crosses 200ms since "nee", proving the old timer was cancelled.
        vcx.background_executor
            .advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_some());
            assert_eq!(editor.read(cx).search_session().query, "");
        });

        // Completing the debounce window for "needle" runs the search once.
        vcx.background_executor.advance_clock(SEARCH_DEBOUNCE_DELAY);
        vcx.run_until_parked();
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_none());
            let session = editor.read(cx).search_session();
            assert_eq!(session.query, "needle");
            assert_eq!(session.matcher.len(), 2);
            assert!(panel.read(cx).is_query_echo("needle", cx));
        });

        // Typing a newer character while "needle" is still in editor session preserves query echo.
        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "-", window, cx);
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).is_query_echo("needle", cx));
            assert!(!panel.read(cx).is_query_echo("unrelated", cx));
        });

        // Clearing the query clears matches immediately without waiting for debounce.
        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..7), "", window, cx);
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_none());
            let session = editor.read(cx).search_session();
            assert_eq!(session.query, "");
            assert!(session.matcher.is_empty());
        });
    }

    #[gpui::test]
    fn large_byte_document_debounces_and_flushes_immediately_on_enter_replace_and_close(
        cx: &mut TestAppContext,
    ) {
        init_search_test_app(cx);
        // Single long line exceeding SEARCH_DEBOUNCE_MAX_BYTES (> 128 KiB, only 2 lines).
        let mut content = String::with_capacity(SEARCH_DEBOUNCE_MAX_BYTES + 256);
        content.push_str("# ");
        content.push_str(&"a".repeat(SEARCH_DEBOUNCE_MAX_BYTES + 32));
        content.push_str("\nmatch_one match_two\n");

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = create_editor_state(EditorLanguage::Yaml, content, false, window, cx);
            editor.update(cx, |s, cx| s.open_search(true, cx));
            let panel = SearchPanel::new(editor.clone(), window, cx);
            panel.update(cx, |p, cx| {
                p.show_with_focus(&Rope::from(""), true, None, false, window, cx);
            });
            SearchTestHarness { editor, panel }
        });

        let (editor, panel) = view.read_with(vcx, |h, _| (h.editor.clone(), h.panel.clone()));
        let search_input = panel.read_with(vcx, |p, _| p.search_input.clone());
        let replace_input = panel.read_with(vcx, |p, _| p.replace_input.clone());

        // Typing into a >128 KiB file is debounced even with only 2 lines.
        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "match_", window, cx);
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_some());
            assert_eq!(editor.read(cx).search_session().query, "");
        });

        // Pressing Enter flushes immediately without waiting for the debounce timer.
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| {
                p.on_action_enter(
                    &Enter {
                        secondary: false,
                        shift: false,
                    },
                    window,
                    cx,
                );
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_none());
            let session = editor.read(cx).search_session();
            assert_eq!(session.query, "match_");
            assert_eq!(session.matcher.len(), 2);
        });

        // Typing a refined query and immediately invoking replace_next flushes first.
        vcx.update(|window, cx| {
            replace_input.update(cx, |input, cx| {
                input.set_value("REPLACED", window, cx);
            });
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(None, "two", window, cx);
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_some());
            assert_eq!(editor.read(cx).search_session().query, "match_");
        });
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| p.replace_next(window, cx));
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_none());
            let text = editor.read(cx).value();
            assert!(text.contains("match_one REPLACED"));
        });

        // Closing the search panel while a debounce is pending cancels it cleanly.
        vcx.update(|window, cx| {
            search_input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..9), "match_one", window, cx);
            });
        });
        vcx.read(|cx| {
            assert!(panel.read(cx).pending_search_task.is_some());
        });
        vcx.update(|window, cx| {
            panel.update(cx, |p, cx| p.hide_with_focus(false, window, cx));
        });
        vcx.background_executor
            .advance_clock(SEARCH_DEBOUNCE_DELAY * 2);
        vcx.run_until_parked();
        vcx.read(|cx| {
            let session = editor.read(cx).search_session();
            assert!(!session.open);
            assert!(!session.is_active());
            assert_ne!(session.query, "match_one");
        });
    }
}
