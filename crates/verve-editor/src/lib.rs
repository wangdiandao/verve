//! Native Material Design 3 YAML and JavaScript code editor for Verve (`0.0.4`).
//!
//! Built directly on `gpui-base` and `gpui-material` (without `gpui-component`),
//! providing Tree-sitter incremental syntax highlighting, structural code folding,
//! Material 3 harmonized syntax colors, static Mihomo YAML and JavaScript override
//! completions, Find & Replace, and inline diagnostics with jump-to-line navigation.

#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod completion;
pub mod diagnostics;
pub mod editor;
pub mod gutter;
pub mod highlighter;
pub mod language;
mod overlay;
mod popovers;
mod search;
mod syntax_context;
pub mod theme;

pub use completion::MihomoCompletionProvider;
pub use diagnostics::{
    EditorDiagnostic, EditorDiagnosticSeverity, apply_diagnostics, clear_diagnostics, jump_to_line,
};
pub use editor::{CodeEditor, create_editor_state};
pub use gpui_base::input::{EditorState, InputEvent};
pub use gutter::GutterStyle;
pub use highlighter::TreeSitterSyntaxHighlighter;
pub use language::{EditorLanguage, init};
pub use theme::MaterialHighlightTheme;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, Entity, EntityInputHandler as _, IntoElement, ParentElement as _, Render,
        Styled as _, TestAppContext, Window, div, px,
    };
    use gpui_base::input::{Enter, Escape, MoveDown, Position};
    use verve_ui_kit::{
        AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, init_ui_kit,
        theme_tokens,
    };

    struct EditorHarness {
        state: Entity<EditorState>,
        readonly: Option<bool>,
        show_gutter: bool,
    }

    impl Render for EditorHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut editor = CodeEditor::new("test-code-editor", &self.state)
                .aria_label("Verve YAML Editor")
                .show_gutter(self.show_gutter)
                .h(px(320.0));
            if let Some(ro) = self.readonly {
                editor = editor.readonly(ro);
            }
            div().size_full().p(px(12.0)).child(editor)
        }
    }

    fn init_test_app(cx: &mut TestAppContext, mode: AppearanceMode) {
        cx.update(|cx| {
            let theme = build_material_theme(
                mode,
                Some(DEFAULT_SEED_ARGB),
                matches!(mode, AppearanceMode::Dark),
            );
            init_ui_kit(theme, cx);
            cx.set_reduce_motion(true);
            init(cx);
        });
    }

    #[gpui::test]
    fn renders_code_editor_in_light_and_dark_material_themes(cx: &mut TestAppContext) {
        init_test_app(cx, AppearanceMode::Light);

        let yaml = "mixed-port: 7890\ndns:\n  enable: true\n  enhanced-mode: fake-ip\n";
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let state = create_editor_state(EditorLanguage::Yaml, yaml, false, window, cx);
            EditorHarness {
                state,
                readonly: None,
                show_gutter: true,
            }
        });
        let state = view.read_with(vcx, |view, _| view.state.clone());

        let light_surface = vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let tokens = theme_tokens(cx);
            assert!(!tokens.is_dark);
            assert_eq!(state.read(cx).value().as_ref(), yaml);
            tokens.surface_container_lowest
        });

        vcx.update(|_, cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(0xFF9C_413D), true);
            apply_theme(dark, cx);
        });
        vcx.run_until_parked();

        let dark_surface = vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let tokens = theme_tokens(cx);
            assert!(tokens.is_dark);
            tokens.surface_container_lowest
        });

        assert_ne!(light_surface, dark_surface);
    }

    #[gpui::test]
    fn applies_diagnostics_renders_popover_and_jumps_to_line(cx: &mut TestAppContext) {
        init_test_app(cx, AppearanceMode::Dark);

        let yaml = "mixed-port: 7890\nmode: invalid_mode\nallow-lan: false\n";
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let state = create_editor_state(EditorLanguage::Yaml, yaml, false, window, cx);
            EditorHarness {
                state,
                readonly: None,
                show_gutter: true,
            }
        });
        let state = view.read_with(vcx, |view, _| view.state.clone());

        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let diags = vec![EditorDiagnostic {
                line: 2,
                column: Some(7),
                severity: EditorDiagnosticSeverity::Error,
                message: "invalid mode value".into(),
                source: Some("verve-compiler".into()),
            }];
            apply_diagnostics(&state, &diags, cx);

            let count = state
                .read(cx)
                .diagnostics()
                .map(|set| set.len())
                .unwrap_or(0);
            assert_eq!(count, 1);

            let entry = state
                .read(cx)
                .diagnostics()
                .unwrap()
                .iter()
                .next()
                .unwrap()
                .clone();
            state.update(cx, |s, cx| s.present_diagnostic(entry, cx));
            window.refresh();
            window.draw(cx).clear(cx);

            jump_to_line(&state, 2, Some(7), window, cx);
            assert_eq!(state.read(cx).cursor_position(), Position::new(1, 6));

            clear_diagnostics(&state, cx);
            assert_eq!(
                state
                    .read(cx)
                    .diagnostics()
                    .map(|set| set.len())
                    .unwrap_or(0),
                0
            );
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn search_panel_queries_navigates_and_respects_readonly(cx: &mut TestAppContext) {
        init_test_app(cx, AppearanceMode::Light);

        let content = "mode: rule\nrules:\n  - DOMAIN,rule.example,DIRECT\n";
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let state = create_editor_state(EditorLanguage::Yaml, content, false, window, cx);
            EditorHarness {
                state,
                readonly: None,
                show_gutter: true,
            }
        });
        let state = view.read_with(vcx, |view, _| view.state.clone());

        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            state.update(cx, |s, cx| {
                s.open_search(true, cx);
                s.set_search_query("rule", true, cx);
            });
            window.refresh();
            window.draw(cx).clear(cx);

            {
                let s = state.read(cx);
                assert!(s.search_session().open);
                assert!(s.search_session().replace_mode);
                assert_eq!(s.search_session().matcher.len(), 3);
            }

            state.update(cx, |s, cx| {
                assert!(s.next_search_match(cx).is_some());
                s.close_search(cx);
            });
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(!state.read(cx).search_session().open);
        });

        // Switch to readonly mode and verify edits and replace mode are rejected.
        view.update(vcx, |view, cx| {
            view.readonly = Some(true);
            cx.notify();
        });
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            state.update(cx, |s, cx| {
                assert!(!s.is_replaceable());
                s.open_search(true, cx);
                assert!(!s.search_session().replace_mode);
                s.replace_text_in_range(None, "mutated", window, cx);
            });
            assert_eq!(state.read(cx).value().as_ref(), content);
        });
    }

    #[gpui::test]
    fn completion_menu_presents_navigates_and_inserts_for_yaml_and_js(cx: &mut TestAppContext) {
        init_test_app(cx, AppearanceMode::Dark);

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let state = create_editor_state(EditorLanguage::Yaml, "mix", false, window, cx);
            EditorHarness {
                state,
                readonly: None,
                show_gutter: true,
            }
        });
        let state = view.read_with(vcx, |view, _| view.state.clone());

        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            state.update(cx, |s, cx| {
                s.focus(window, cx);
                s.set_selected_range(3..3, cx);
                s.show_completions(window, cx);
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            {
                let menu = state.read(cx).completion_menu_state();
                assert!(menu.open, "completion menu should open for YAML prefix");
                assert!(menu.items.iter().any(|item| item.label == "mixed-port"));
            }
            // Route MoveDown + Enter through the overlay action handler.
            state.update(cx, |s, cx| {
                assert!(s.route_overlay_action(Box::new(MoveDown), window, cx));
                assert!(s.route_overlay_action(Box::new(Escape), window, cx));
            });
            assert!(!state.read(cx).completion_menu_state().open);

            // Re-open and accept first completion via Enter.
            state.update(cx, |s, cx| {
                s.show_completions(window, cx);
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            state.update(cx, |s, cx| {
                assert!(s.route_overlay_action(
                    Box::new(Enter {
                        secondary: false,
                        shift: false,
                    }),
                    window,
                    cx,
                ));
            });
        });
        vcx.run_until_parked();

        vcx.read(|cx| {
            assert_eq!(state.read(cx).value().as_ref(), "mixed-port: 7890");
        });

        // Also verify JavaScript editor completion workflow.
        let (js_view, js_vcx) = cx.add_window_view(|window, cx| {
            let state =
                create_editor_state(EditorLanguage::JavaScript, "config.r", false, window, cx);
            EditorHarness {
                state,
                readonly: None,
                show_gutter: true,
            }
        });
        let js_state = js_view.read_with(js_vcx, |view, _| view.state.clone());

        js_vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
            js_state.update(cx, |s, cx| {
                s.focus(window, cx);
                s.set_selected_range(8..8, cx);
                s.show_completions(window, cx);
            });
        });
        js_vcx.run_until_parked();

        js_vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let menu = js_state.read(cx).completion_menu_state();
            assert!(menu.open, "completion menu should open for JS prefix");
            assert!(menu.items.iter().any(|item| item.label == "config.rules"));
        });
    }
}
