//! Workbench bottom output panel: collapsible Diagnostics list with jump-to-line
//! and QuickJS Script Console output.

use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, ControlSize,
    Divider, IconButton,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{mono_font_family, segmented_group, theme_tokens};

use crate::shell::nav::symbol_icon;

use super::{OverrideWorkbenchSheet, WorkbenchPanelTab};

impl OverrideWorkbenchSheet {
    pub(super) fn render_output_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let selected_panel = match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => "diagnostics",
            WorkbenchPanelTab::Console => "console",
        };
        let weak_panel = cx.weak_entity();
        let panel_switcher = segmented_group(
            ButtonGroup::connected(
                "workbench-panel-tabs",
                rust_i18n::t!("profiles.workbench.panel_tabs_label").into_owned(),
                [
                    ButtonGroupItem::new(
                        "diagnostics",
                        rust_i18n::t!(
                            "profiles.workbench.diagnostics_tab",
                            count = self.diagnostics.len()
                        )
                        .into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "console",
                        rust_i18n::t!(
                            "profiles.workbench.console_tab",
                            count = self.console_logs.len()
                        )
                        .into_owned(),
                    ),
                ],
            )
            .size(ControlSize::ExtraSmall)
            .selection(
                ButtonGroupSelection::SingleRequired,
                [selected_panel.into()],
            )
            .on_change(move |selected, _, cx| {
                if let Some(first) = selected.first() {
                    let next = match first.as_ref() {
                        "console" => WorkbenchPanelTab::Console,
                        _ => WorkbenchPanelTab::Diagnostics,
                    };
                    let _ = weak_panel.update(cx, |this, cx| {
                        this.set_panel_tab(next, cx);
                    });
                }
            }),
        );

        let weak_toggle = cx.weak_entity();
        let mut right_controls = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0));

        if self.panel_tab == WorkbenchPanelTab::Console && !self.console_logs.is_empty() {
            let weak_clear = cx.weak_entity();
            right_controls = right_controls.child(
                Button::new(
                    "workbench-clear-console-btn",
                    rust_i18n::t!("profiles.workbench.clear_console_btn").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Text)
                .on_activate(move |_, cx| {
                    let _ = weak_clear.update(cx, |this, cx| {
                        this.clear_console_logs(cx);
                    });
                }),
            );
        }

        let toggle_label = if self.panel_open {
            rust_i18n::t!("profiles.workbench.collapse_panel_btn").into_owned()
        } else {
            rust_i18n::t!("profiles.workbench.expand_panel_btn").into_owned()
        };
        let toggle_icon = if self.panel_open {
            Symbol::EXPAND_MORE
        } else {
            Symbol::EXPAND_LESS
        };
        right_controls = right_controls.child(
            IconButton::new(
                "workbench-toggle-panel-btn",
                toggle_label,
                symbol_icon(toggle_icon),
            )
            .size(ControlSize::ExtraSmall)
            .on_activate(move |_, cx| {
                let _ = weak_toggle.update(cx, |this, cx| {
                    this.toggle_panel(cx);
                });
            }),
        );

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(panel_switcher)
            .child(right_controls);

        let mut container = div()
            .id("workbench-output-panel")
            .w_full()
            .flex_none()
            .rounded(px(12.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header);

        if !self.panel_open {
            return container;
        }

        container = container.child(Divider::horizontal());

        let mut body = div()
            .id("workbench-output-scroll")
            .w_full()
            .max_h(px(180.0))
            .overflow_y_scroll()
            .track_scroll(&self.panel_scroll)
            .flex()
            .flex_col()
            .gap(px(6.0));

        match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => {
                if self.diagnostics.is_empty() {
                    body = body.child(
                        div()
                            .py(px(6.0))
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("profiles.workbench.no_diagnostics").into_owned()),
                    );
                } else {
                    for (idx, diag) in self.diagnostics.iter().enumerate() {
                        let weak_jump = cx.weak_entity();
                        let line_badge = match (diag.line, diag.column) {
                            (Some(line), Some(col)) => {
                                rust_i18n::t!("profiles.workbench.line_col", line = line, col = col)
                                    .into_owned()
                            }
                            (Some(line), None) => {
                                rust_i18n::t!("profiles.workbench.line_only", line = line)
                                    .into_owned()
                            }
                            _ => {
                                rust_i18n::t!("profiles.workbench.line_only", line = 1).into_owned()
                            }
                        };

                        let row = div()
                            .id(("workbench-diagnostic-row", idx))
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(tokens.surface_container_low)
                            .border_1()
                            .border_color(tokens.outline_variant)
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                let _ = weak_jump.update(cx, |this, cx| {
                                    this.jump_to_diagnostic(idx, window, cx);
                                });
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .when(!diag.stage.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(6.0))
                                        .bg(tokens.error_container)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(tokens.on_error_container)
                                        .child(diag.stage.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(tokens.surface_container_high)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.on_surface_variant)
                                    .child(line_badge),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(tokens.on_surface)
                                    .child(diag.message.clone()),
                            );
                        body = body.child(row);
                    }
                }
            }
            WorkbenchPanelTab::Console => {
                if self.console_logs.is_empty() {
                    body = body.child(
                        div()
                            .py(px(6.0))
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("profiles.workbench.no_console_logs").into_owned(),
                            ),
                    );
                } else {
                    for (idx, log) in self.console_logs.iter().enumerate() {
                        body = body.child(
                            div()
                                .id(("workbench-console-row", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(tokens.surface_container_lowest)
                                .font_family(mono_font.clone())
                                .text_xs()
                                .text_color(tokens.on_surface)
                                .child(format!("[{}] {}", log.stage, log.message)),
                        );
                    }
                }
            }
        }

        container.child(body)
    }
}
