//! Workbench tab bar and editor toolbar rendering.

use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
use gpui_base::TestSupportExt as _;
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, ControlSize,
    IconButton, IconToggleButton, Switch,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{segmented_group, theme_tokens};

use crate::shell::nav::symbol_icon;

use super::{OverrideWorkbenchScope, OverrideWorkbenchSheet, OverrideWorkbenchTab};

impl OverrideWorkbenchSheet {
    pub(super) fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles = self.store.read(cx).profiles().clone();
        let selected_id = self.active_tab.id_str();
        let scope_for_cb = self.scope.clone();
        let weak_tab = cx.weak_entity();

        let items: Vec<ButtonGroupItem> = match &self.scope {
            OverrideWorkbenchScope::Profile { .. } => vec![
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RawYaml.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_raw").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::Merge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_merge").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::Script.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_script").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                ),
            ],
            OverrideWorkbenchScope::Global => vec![
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::GlobalMerge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_merge").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::GlobalScript.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_script").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                ),
            ],
        };

        let switcher = segmented_group(
            ButtonGroup::connected(
                "workbench-tab-group",
                rust_i18n::t!("profiles.workbench.tabs_label").into_owned(),
                items,
            )
            .size(ControlSize::Small)
            .selection(ButtonGroupSelection::SingleRequired, [selected_id.into()])
            .on_change(move |selected, window, cx| {
                if let Some(first) = selected.first()
                    && let Some(next) =
                        OverrideWorkbenchTab::from_id_str(first.as_ref(), &scope_for_cb)
                {
                    let _ = weak_tab.update(cx, |this, cx| {
                        this.select_tab(next, window, cx);
                    });
                }
            }),
        );

        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(switcher);

        match (&self.scope, self.active_tab) {
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalMerge) => {
                let cmds = self.commands.clone();
                row = row.child(
                    div().flex_none().child(
                        Switch::new(
                            "workbench-global-merge-switch",
                            rust_i18n::t!("profiles.workbench.global_merge_toggle").into_owned(),
                            profiles.global_merge_enabled,
                        )
                        .on_change(move |enabled, _, _| {
                            cmds.set_global_overrides_enabled(Some(enabled), None);
                        }),
                    ),
                );
            }
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalScript) => {
                let cmds = self.commands.clone();
                row = row.child(
                    div().flex_none().child(
                        Switch::new(
                            "workbench-global-script-switch",
                            rust_i18n::t!("profiles.workbench.global_script_toggle").into_owned(),
                            profiles.global_script_enabled,
                        )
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
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(tokens.surface_container_high)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(rust_i18n::t!("profiles.workbench.readonly_badge").into_owned()),
            );
        } else {
            let weak_save = cx.weak_entity();
            left = left.child(
                Button::new(
                    "workbench-save-btn",
                    rust_i18n::t!("profiles.workbench.save_apply_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Filled)
                .leading_icon(symbol_icon(Symbol::SAVE))
                .disabled(controls_disabled)
                .on_activate(move |window, cx| {
                    let _ = weak_save.update(cx, |this, cx| {
                        this.save_and_apply(window, cx);
                    });
                }),
            );

            let weak_validate = cx.weak_entity();
            left = left.child(
                Button::new(
                    "workbench-validate-btn",
                    rust_i18n::t!("profiles.workbench.validate_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                .disabled(controls_disabled)
                .on_activate(move |window, cx| {
                    let _ = weak_validate.update(cx, |this, cx| {
                        this.validate_draft(window, cx);
                    });
                }),
            );

            if self.active_tab.supports_trial() {
                let weak_trial = cx.weak_entity();
                left = left.child(
                    Button::new(
                        "workbench-test-run-btn",
                        rust_i18n::t!("profiles.workbench.test_run_btn").into_owned(),
                    )
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Outlined)
                    .leading_icon(symbol_icon(Symbol::SCIENCE))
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
                    .variant(ButtonVariant::Outlined)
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
        let weak_wrap = cx.weak_entity();

        let right = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .child(
                IconToggleButton::standard(
                    "workbench-word-wrap-btn",
                    rust_i18n::t!("profiles.workbench.word_wrap_btn").into_owned(),
                    symbol_icon(Symbol::WRAP_TEXT),
                    self.soft_wrap,
                )
                .size(ControlSize::Small)
                .on_change(move |_, window, cx| {
                    let _ = weak_wrap.update(cx, |this, cx| {
                        this.toggle_soft_wrap(window, cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-search-btn",
                    rust_i18n::t!("profiles.workbench.search_btn").into_owned(),
                    symbol_icon(Symbol::SEARCH),
                )
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = weak_search.update(cx, |this, cx| {
                        this.open_search(cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-copy-btn",
                    rust_i18n::t!("profiles.workbench.copy_btn").into_owned(),
                    symbol_icon(Symbol::CONTENT_COPY),
                )
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_content(cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-open-external-btn",
                    rust_i18n::t!("profiles.workbench.open_external_btn").into_owned(),
                    symbol_icon(Symbol::OPEN_IN_NEW),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = weak_open.update(cx, |this, cx| {
                        this.open_externally(window, cx);
                    });
                }),
            );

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
