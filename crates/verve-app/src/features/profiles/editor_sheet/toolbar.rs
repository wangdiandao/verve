//! Workbench tab bar and editor toolbar rendering styled with Concept C ("Editorial Sanctuary")
//! `ModeButtonGroup`, `MorphLoader` busy feedback, `TonalPill`, and plain tooltips.

use gpui::{Context, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
use gpui_base::TestSupportExt as _;
use gpui_material::theme::ColorRole;
use gpui_material::{
    Button, ButtonVariant, ControlSize, IconButton, IconToggleButton, Switch, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{
    ModeButtonGroup, ModeOption, MorphLoader, TonalPill, TonalPillTone, theme_tokens,
};

use crate::shell::nav::symbol_icon;

use super::{
    OverrideWorkbenchScope, OverrideWorkbenchSheet, OverrideWorkbenchTab, WorkbenchBusyAction,
};

impl OverrideWorkbenchSheet {
    pub(super) fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let profiles = self.store.read(cx).profiles().clone();
        let selected_id = self.active_tab.id_str();
        let scope_for_cb = self.scope.clone();
        let weak_tab = cx.weak_entity();

        let tabs_disabled = self.busy;
        let options: Vec<ModeOption> = match &self.scope {
            OverrideWorkbenchScope::Profile { .. } => vec![
                ModeOption::new(
                    OverrideWorkbenchTab::RawYaml.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_raw").into_owned(),
                )
                .disabled(tabs_disabled),
                ModeOption::new(
                    OverrideWorkbenchTab::Merge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_merge").into_owned(),
                )
                .disabled(tabs_disabled),
                ModeOption::new(
                    OverrideWorkbenchTab::Script.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_script").into_owned(),
                )
                .disabled(tabs_disabled),
                ModeOption::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                )
                .disabled(tabs_disabled),
            ],
            OverrideWorkbenchScope::Global => vec![
                ModeOption::new(
                    OverrideWorkbenchTab::GlobalMerge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_merge").into_owned(),
                )
                .disabled(tabs_disabled),
                ModeOption::new(
                    OverrideWorkbenchTab::GlobalScript.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_script").into_owned(),
                )
                .disabled(tabs_disabled),
                ModeOption::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                )
                .disabled(tabs_disabled),
            ],
        };

        let switcher = ModeButtonGroup::new(
            "workbench-tab-group",
            rust_i18n::t!("profiles.workbench.tabs_label").into_owned(),
            options,
        )
        .selected(selected_id)
        .size(ControlSize::Small)
        .on_change(move |selected, window, cx| {
            if let Some(next) = OverrideWorkbenchTab::from_id_str(selected.as_ref(), &scope_for_cb)
            {
                let _ = weak_tab.update(cx, |this, cx| {
                    this.select_tab(next, window, cx);
                });
            }
        });

        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(switcher);
        if self.active_tab == OverrideWorkbenchTab::RawYaml {
            let weak = cx.weak_entity();
            row = row.child(
                Button::tonal(
                    "workbench-visual",
                    rust_i18n::t!("profiles.workbench.visual").into_owned(),
                )
                .disabled(self.busy || self.loading)
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = weak.update(cx, |sheet, cx| sheet.open_visual(cx));
                }),
            );
        }

        match (&self.scope, self.active_tab) {
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalMerge) => {
                let cmds = self.commands.clone();
                let label = rust_i18n::t!("profiles.workbench.global_merge_toggle").into_owned();
                row = row.child(
                    div()
                        .flex_none()
                        .pl(px(14.0))
                        .pr(px(8.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(tokens.surface_container_low)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Text::label_large(label.clone())
                                .emphasized(true)
                                .color(ColorRole::OnSurface),
                        )
                        .child(
                            Switch::new(
                                "workbench-global-merge-switch",
                                label,
                                profiles.global_merge_enabled,
                            )
                            .show_label(false)
                            .on_change(move |enabled, _, _| {
                                cmds.set_global_overrides_enabled(Some(enabled), None);
                            }),
                        ),
                );
            }
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalScript) => {
                let cmds = self.commands.clone();
                let label = rust_i18n::t!("profiles.workbench.global_script_toggle").into_owned();
                row = row.child(
                    div()
                        .flex_none()
                        .pl(px(14.0))
                        .pr(px(8.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(tokens.surface_container_low)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Text::label_large(label.clone())
                                .emphasized(true)
                                .color(ColorRole::OnSurface),
                        )
                        .child(
                            Switch::new(
                                "workbench-global-script-switch",
                                label,
                                profiles.global_script_enabled,
                            )
                            .show_label(false)
                            .on_change(move |enabled, _, _| {
                                cmds.set_global_overrides_enabled(None, Some(enabled));
                            }),
                        ),
                );
            }
            _ => {}
        }

        row
    }

    pub(super) fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let readonly = self.active_tab.is_readonly();
        let controls_disabled = self.busy || self.loading;
        let is_dirty = self.is_dirty(cx);
        let is_large = self.is_large_document(cx);

        let mut left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));

        if readonly {
            left = left.child(
                div()
                    .id("workbench-readonly-badge")
                    .test_support()
                    .flex_none()
                    .child(
                        TonalPill::new(
                            rust_i18n::t!("profiles.workbench.readonly_badge").into_owned(),
                        )
                        .tone(TonalPillTone::Secondary)
                        .leading_icon(symbol_icon(Symbol::LOCK).size(px(14.0))),
                    ),
            );
        } else {
            let weak_save = cx.weak_entity();
            let save_label = rust_i18n::t!("profiles.workbench.save_apply_btn").into_owned();
            left = left.child(
                Button::new("workbench-save-btn", save_label.clone())
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Filled)
                    .leading_icon(if self.busy_action == WorkbenchBusyAction::Saving {
                        MorphLoader::new("workbench-save-loader", save_label)
                            .size(px(16.0))
                            .color(tokens.on_primary)
                            .into_any_element()
                    } else {
                        symbol_icon(Symbol::SAVE).into_any_element()
                    })
                    .disabled(controls_disabled)
                    .on_activate(move |window, cx| {
                        let _ = weak_save.update(cx, |this, cx| {
                            this.save_and_apply(window, cx);
                        });
                    }),
            );

            if is_dirty {
                left = left.child(
                    div()
                        .id("workbench-dirty-badge")
                        .test_support()
                        .flex_none()
                        .child(
                            TonalPill::new(
                                rust_i18n::t!("profiles.workbench.unsaved_badge").into_owned(),
                            )
                            .tone(TonalPillTone::Warning)
                            .leading_dot(true),
                        ),
                );
            }

            let weak_validate = cx.weak_entity();
            let validate_label = rust_i18n::t!("profiles.workbench.validate_btn").into_owned();
            left = left.child(
                Button::new("workbench-validate-btn", validate_label.clone())
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::FilledTonal)
                    .leading_icon(if self.busy_action == WorkbenchBusyAction::Validating {
                        MorphLoader::new("workbench-validate-loader", validate_label)
                            .size(px(16.0))
                            .color(tokens.on_secondary_container)
                            .into_any_element()
                    } else {
                        symbol_icon(Symbol::PLAY_ARROW).into_any_element()
                    })
                    .disabled(controls_disabled)
                    .on_activate(move |window, cx| {
                        let _ = weak_validate.update(cx, |this, cx| {
                            this.validate_draft(window, cx);
                        });
                    }),
            );

            if self.active_tab.supports_trial() {
                let weak_trial = cx.weak_entity();
                let trial_label = rust_i18n::t!("profiles.workbench.test_run_btn").into_owned();
                left = left.child(
                    Button::new("workbench-test-run-btn", trial_label.clone())
                        .size(ControlSize::Small)
                        .variant(ButtonVariant::FilledTonal)
                        .leading_icon(if self.busy_action == WorkbenchBusyAction::TrialRunning {
                            MorphLoader::new("workbench-trial-loader", trial_label)
                                .size(px(16.0))
                                .color(tokens.on_secondary_container)
                                .into_any_element()
                        } else {
                            symbol_icon(Symbol::SCIENCE).into_any_element()
                        })
                        .disabled(controls_disabled)
                        .on_activate(move |window, cx| {
                            let _ = weak_trial.update(cx, |this, cx| {
                                this.run_trial(window, cx);
                            });
                        }),
                );
            }

            if self.active_tab.starter_template().is_some() {
                let weak_tpl = cx.weak_entity();
                left = left.child(
                    Button::new(
                        "workbench-template-btn",
                        rust_i18n::t!("profiles.workbench.template_btn").into_owned(),
                    )
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Text)
                    .leading_icon(symbol_icon(Symbol::CODE))
                    .disabled(controls_disabled)
                    .on_activate(move |window, cx| {
                        let _ = weak_tpl.update(cx, |this, cx| {
                            this.apply_starter_template(window, cx);
                        });
                    }),
                );
            }
        }

        let weak_search = cx.weak_entity();
        let weak_copy = cx.weak_entity();
        let weak_open = cx.weak_entity();
        let weak_reload = cx.weak_entity();
        let weak_wrap = cx.weak_entity();

        let wrap_label = rust_i18n::t!("profiles.workbench.word_wrap_btn").into_owned();
        let wrap_tooltip = if is_large {
            rust_i18n::t!("profiles.workbench.word_wrap_large_disabled_tooltip").into_owned()
        } else {
            wrap_label.clone()
        };
        let search_label = rust_i18n::t!("profiles.workbench.search_btn").into_owned();
        let copy_label = rust_i18n::t!("profiles.workbench.copy_btn").into_owned();
        let reload_label = rust_i18n::t!("profiles.workbench.reload_btn").into_owned();
        let external_label = rust_i18n::t!("profiles.workbench.open_external_btn").into_owned();

        let mut right = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .child(Tooltip::plain(
                "workbench-word-wrap-tip",
                IconToggleButton::standard(
                    "workbench-word-wrap-btn",
                    wrap_label,
                    symbol_icon(Symbol::WRAP_TEXT),
                    self.soft_wrap && !is_large,
                )
                .size(ControlSize::Small)
                .disabled(is_large)
                .on_change(move |_, window, cx| {
                    let _ = weak_wrap.update(cx, |this, cx| {
                        this.toggle_soft_wrap(window, cx);
                    });
                }),
                wrap_tooltip,
            ))
            .child(Tooltip::plain(
                "workbench-search-tip",
                IconButton::new(
                    "workbench-search-btn",
                    search_label.clone(),
                    symbol_icon(Symbol::SEARCH),
                )
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = weak_search.update(cx, |this, cx| {
                        this.open_search(cx);
                    });
                }),
                search_label,
            ))
            .child(Tooltip::plain(
                "workbench-copy-tip",
                IconButton::new(
                    "workbench-copy-btn",
                    copy_label.clone(),
                    symbol_icon(Symbol::CONTENT_COPY),
                )
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_content(cx);
                    });
                }),
                copy_label,
            ))
            .child(Tooltip::plain(
                "workbench-reload-tip",
                IconButton::new(
                    "workbench-reload-btn",
                    reload_label.clone(),
                    symbol_icon(Symbol::REFRESH),
                )
                .size(ControlSize::Small)
                .disabled(controls_disabled)
                .on_activate(move |window, cx| {
                    let _ = weak_reload.update(cx, |this, cx| {
                        this.reload_from_disk(window, cx);
                    });
                }),
                reload_label,
            ))
            .child(Tooltip::plain(
                "workbench-open-external-tip",
                IconButton::new(
                    "workbench-open-external-btn",
                    external_label.clone(),
                    symbol_icon(Symbol::OPEN_IN_NEW),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = weak_open.update(cx, |this, cx| {
                        this.open_externally(window, cx);
                    });
                }),
                external_label,
            ));

        if self.active_tab.supports_trial() {
            let read = cx.weak_entity();
            let write = cx.weak_entity();
            let import = rust_i18n::t!("plugin_files.import").into_owned();
            let export = rust_i18n::t!("plugin_files.export").into_owned();
            right = right
                .child(Tooltip::plain(
                    "workbench-import-file-tip",
                    IconButton::new(
                        "workbench-import-file",
                        import.clone(),
                        symbol_icon(Symbol::FILE_OPEN),
                    )
                    .size(ControlSize::Small)
                    .disabled(controls_disabled)
                    .on_activate(move |window, cx| {
                        let _ = read.update(cx, |sheet, cx| sheet.import_file(window, cx));
                    }),
                    import,
                ))
                .child(Tooltip::plain(
                    "workbench-export-file-tip",
                    IconButton::new(
                        "workbench-export-file",
                        export.clone(),
                        symbol_icon(Symbol::DOWNLOAD),
                    )
                    .size(ControlSize::Small)
                    .disabled(controls_disabled || self.loaded_file_path.is_none())
                    .on_activate(move |window, cx| {
                        let _ = write.update(cx, |sheet, cx| sheet.export_file(window, cx));
                    }),
                    export,
                ));
        }

        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left)
            .child(right)
    }
}
