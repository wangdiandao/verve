//! Scoped right-hand `verve-editor` side sheets owned by the Settings feature slice:
//! - [`DnsYamlEditorSheet`]: native YAML editor for `SyncableConfig::dns.raw_yaml` with
//!   live validation diagnostics, starter template, word-wrap, search, and Save & Apply.
//! - [`ActiveRuntimePreviewSheet`]: read-only preview of compiled `runtime/active.yaml`.

use gpui::{
    ClipboardItem, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Styled,
    Window, div, prelude::FluentBuilder, px,
};
use gpui_material::{Button, ControlSize, IconButton, IconToggleButton, SemanticTone, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::compiler::CompileDiagnostic;
use verve_core::config::DEFAULT_DNS_RAW_YAML;
use verve_core::{CoreError, OverrideTarget};
use verve_editor::{
    CodeEditor, EditorDiagnostic, EditorDiagnosticSeverity, EditorLanguage, EditorState,
    apply_diagnostics, clear_diagnostics, create_editor_state, set_soft_wrap,
};
use verve_ui_kit::{MorphLoader, TonalPill, TonalPillTone, theme_tokens};

use super::tonal_banner;
use crate::bridge::{CommandDispatcher, UiStore};
use crate::shell::nav::symbol_icon;

/// Scoped 680px side sheet editing `SyncableConfig::dns.raw_yaml` in native `verve-editor`.
pub struct DnsYamlEditorSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    editor_state: Entity<EditorState>,
    saved_content: String,
    saving: bool,
    soft_wrap: bool,
    error_message: Option<String>,
}

impl DnsYamlEditorSheet {
    /// Creates a new [`DnsYamlEditorSheet`] pre-populated with the active DNS raw YAML.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_yaml = {
            let dns = &store.read(cx).settings().syncable.dns;
            if dns.raw_yaml.trim().is_empty() {
                DEFAULT_DNS_RAW_YAML.to_owned()
            } else {
                dns.raw_yaml.clone()
            }
        };

        let editor_state =
            create_editor_state(EditorLanguage::Yaml, &initial_yaml, false, window, cx);
        set_soft_wrap(&editor_state, false, window, cx);

        Self {
            store,
            commands,
            editor_state,
            saved_content: initial_yaml,
            saving: false,
            soft_wrap: false,
            error_message: None,
        }
    }

    /// Replaces the editor contents programmatically (used by tests and starter template action).
    pub fn set_content(&mut self, yaml: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_state.update(cx, |state, cx| {
            state.set_value(yaml, window, cx);
        });
        clear_diagnostics(&self.editor_state, cx);
        self.error_message = None;
        cx.notify();
    }

    /// Returns the current editor text.
    pub fn current_content(&self, cx: &gpui::App) -> String {
        self.editor_state.read(cx).value().to_string()
    }

    /// Returns `true` when the editor buffer differs from the last saved DNS YAML content.
    pub fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.current_content(cx) != self.saved_content
    }

    /// Returns the current inline error message, if any.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Saves the raw DNS YAML, switches `dns.mode` to `"yaml"`, enables DNS override,
    /// and validates/applies via [`CommandDispatcher::request_update_dns_settings`].
    pub fn save_and_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let raw_yaml = self.editor_state.read(cx).value().to_string();
        let saved_yaml = raw_yaml.clone();
        let mut next_dns = self.store.read(cx).settings().syncable.dns.clone();
        next_dns.enabled = true;
        next_dns.mode = "yaml".into();
        next_dns.raw_yaml = raw_yaml;

        self.saving = true;
        self.error_message = None;
        clear_diagnostics(&self.editor_state, cx);
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_dns_settings(next_dns).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.saving = false;
                        match res {
                            Ok(()) => {
                                this.saved_content = saved_yaml;
                                clear_diagnostics(&this.editor_state, cx);
                                this.error_message = None;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.dns.yaml_saved_toast").into_owned(),
                                );
                            }
                            Err(CoreError::Compile(diag)) => {
                                let editor_diag = map_diagnostic(&diag);
                                apply_diagnostics(&this.editor_state, &[editor_diag], cx);
                                this.error_message = Some(diag.to_string());
                            }
                            Err(err) => {
                                this.error_message = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn toggle_word_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        set_soft_wrap(&self.editor_state, self.soft_wrap, window, cx);
        cx.notify();
    }
}

impl Render for DnsYamlEditorSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let save_view = cx.weak_entity();
        let save_label = rust_i18n::t!("profiles.workbench.save_apply_btn").into_owned();
        let save_busy = self.saving;
        let save_btn = Button::filled("dns-yaml-save-apply", save_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if save_busy {
                MorphLoader::new("dns-yaml-saving-loader", save_label)
                    .size(px(16.0))
                    .color(tokens.on_primary)
                    .into_any_element()
            } else {
                symbol_icon(Symbol::SAVE).into_any_element()
            })
            .disabled(save_busy)
            .on_activate(move |window, cx| {
                let _ = save_view.update(cx, |this, cx| {
                    this.save_and_apply(window, cx);
                });
            });

        let tpl_view = cx.weak_entity();
        let template_btn = Button::tonal(
            "dns-yaml-template",
            rust_i18n::t!("profiles.workbench.template_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CODE))
        .on_activate(move |window, cx| {
            let _ = tpl_view.update(cx, |this, cx| {
                this.set_content(DEFAULT_DNS_RAW_YAML.to_owned(), window, cx);
            });
        });

        let wrap_view = cx.weak_entity();
        let wrap_label = rust_i18n::t!("profiles.workbench.word_wrap_btn").into_owned();
        let wrap_btn = Tooltip::plain(
            "dns-yaml-word-wrap-tooltip",
            IconToggleButton::standard(
                "dns-yaml-word-wrap",
                wrap_label.clone(),
                symbol_icon(Symbol::WRAP_TEXT),
                self.soft_wrap,
            )
            .on_change(move |_, window, cx| {
                let _ = wrap_view.update(cx, |this, cx| {
                    this.toggle_word_wrap(window, cx);
                });
            }),
            wrap_label,
        );

        let search_editor = self.editor_state.clone();
        let search_label = rust_i18n::t!("profiles.workbench.search_btn").into_owned();
        let search_btn = Tooltip::plain(
            "dns-yaml-search-tooltip",
            IconButton::standard(
                "dns-yaml-search",
                search_label.clone(),
                symbol_icon(Symbol::SEARCH),
            )
            .on_activate(move |_, cx| {
                search_editor.update(cx, |state, cx| {
                    state.open_search(false, cx);
                });
            }),
            search_label,
        );

        let copy_editor = self.editor_state.clone();
        let copy_commands = self.commands.clone();
        let copy_label = rust_i18n::t!("profiles.workbench.copy_btn").into_owned();
        let copy_btn = Tooltip::plain(
            "dns-yaml-copy-tooltip",
            IconButton::standard(
                "dns-yaml-copy",
                copy_label.clone(),
                symbol_icon(Symbol::CONTENT_COPY),
            )
            .on_activate(move |_, cx| {
                let text = copy_editor.read(cx).value().to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                copy_commands
                    .notify_info(rust_i18n::t!("profiles.workbench.copied_toast").into_owned());
            }),
            copy_label,
        );

        let toolbar = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(save_btn)
                    .child(template_btn),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(wrap_btn)
                    .child(search_btn)
                    .child(copy_btn),
            );

        div()
            .id("settings-dns-yaml-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(toolbar)
            .when_some(self.error_message.clone(), |el, msg| {
                el.child(
                    tonal_banner("dns-yaml-error-banner", msg, SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(360.0))
                    .w_full()
                    .rounded(px(16.0))
                    .overflow_hidden()
                    .bg(tokens.surface_container_lowest)
                    .child(
                        CodeEditor::new("settings-dns-yaml-editor", &self.editor_state).aria_label(
                            rust_i18n::t!("settings.dns.yaml_editor_aria_label").into_owned(),
                        ),
                    ),
            )
    }
}

/// Scoped read-only 680px side sheet displaying `runtime/active.yaml` in `verve-editor`.
pub struct ActiveRuntimePreviewSheet {
    commands: CommandDispatcher,
    editor_state: Entity<EditorState>,
    loading: bool,
    soft_wrap: bool,
    empty_notice: Option<String>,
}

impl ActiveRuntimePreviewSheet {
    /// Creates an [`ActiveRuntimePreviewSheet`] and loads `runtime/active.yaml` asynchronously.
    pub fn new(commands: CommandDispatcher, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor_state = create_editor_state(EditorLanguage::Yaml, "", true, window, cx);
        set_soft_wrap(&editor_state, false, window, cx);

        let mut sheet = Self {
            commands,
            editor_state,
            loading: true,
            soft_wrap: false,
            empty_notice: None,
        };
        sheet.reload(window, cx);
        sheet
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.empty_notice = None;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .read_override_content(OverrideTarget::ActiveRuntimeYaml)
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.loading = false;
                        match res {
                            Ok(content) if content.trim().is_empty() => {
                                this.empty_notice = Some(
                                    rust_i18n::t!("settings.kernel.active_yaml_empty").into_owned(),
                                );
                            }
                            Ok(content) => {
                                this.editor_state.update(cx, |state, cx| {
                                    state.set_value(content, window, cx);
                                });
                            }
                            Err(err) => {
                                this.empty_notice = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }
}

impl Render for ActiveRuntimePreviewSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let wrap_view = cx.weak_entity();
        let wrap_label = rust_i18n::t!("profiles.workbench.word_wrap_btn").into_owned();
        let wrap_btn = Tooltip::plain(
            "active-yaml-word-wrap-tooltip",
            IconToggleButton::standard(
                "active-yaml-word-wrap",
                wrap_label.clone(),
                symbol_icon(Symbol::WRAP_TEXT),
                self.soft_wrap,
            )
            .on_change(move |_, window, cx| {
                let _ = wrap_view.update(cx, |this, cx| {
                    this.soft_wrap = !this.soft_wrap;
                    set_soft_wrap(&this.editor_state, this.soft_wrap, window, cx);
                    cx.notify();
                });
            }),
            wrap_label,
        );

        let copy_editor = self.editor_state.clone();
        let copy_commands = self.commands.clone();
        let copy_btn = Button::tonal(
            "active-yaml-copy",
            rust_i18n::t!("common.copy").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CONTENT_COPY))
        .on_activate(move |_, cx| {
            let text = copy_editor.read(cx).value().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            copy_commands
                .notify_info(rust_i18n::t!("profiles.workbench.copied_toast").into_owned());
        });

        let refresh_view = cx.weak_entity();
        let refresh_label = rust_i18n::t!("common.refresh").into_owned();
        let refresh_busy = self.loading;
        let refresh_btn = Button::tonal("active-yaml-refresh", refresh_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if refresh_busy {
                MorphLoader::new("active-yaml-loading-loader", refresh_label)
                    .size(px(16.0))
                    .into_any_element()
            } else {
                symbol_icon(Symbol::REFRESH).into_any_element()
            })
            .disabled(refresh_busy)
            .on_activate(move |window, cx| {
                let _ = refresh_view.update(cx, |this, cx| {
                    this.reload(window, cx);
                });
            });

        let toolbar = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                TonalPill::new(rust_i18n::t!("profiles.workbench.readonly_badge").into_owned())
                    .tone(TonalPillTone::Secondary),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(wrap_btn)
                    .child(copy_btn)
                    .child(refresh_btn),
            );

        div()
            .id("settings-active-yaml-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(toolbar)
            .when_some(self.empty_notice.clone(), |el, msg| {
                el.child(
                    tonal_banner("active-yaml-empty-banner", msg, SemanticTone::Info)
                        .icon(symbol_icon(Symbol::INFO)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(360.0))
                    .w_full()
                    .rounded(px(16.0))
                    .overflow_hidden()
                    .bg(tokens.surface_container_lowest)
                    .child(
                        CodeEditor::new("settings-active-yaml-editor", &self.editor_state)
                            .aria_label(
                                rust_i18n::t!("settings.kernel.active_yaml_title").into_owned(),
                            ),
                    ),
            )
    }
}

fn map_diagnostic(diag: &CompileDiagnostic) -> EditorDiagnostic {
    EditorDiagnostic {
        line: diag.line.unwrap_or(1).max(1),
        column: diag.column.filter(|&col| col > 0),
        severity: EditorDiagnosticSeverity::Error,
        message: diag.message.clone(),
        source: (!diag.stage.trim().is_empty()).then(|| diag.stage.clone()),
    }
}
