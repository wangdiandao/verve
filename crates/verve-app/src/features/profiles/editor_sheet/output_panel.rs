//! Workbench bottom output panel: collapsible Diagnostics list with jump-to-line,
//! QuickJS Script Console output, and the per-key change summary of a trial run.

use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, ControlSize,
    Divider, IconButton,
};
use gpui_material_symbols::Symbol;
use verve_core::compiler::{
    CompileDiagnostic, ItemDelta, KeyChange, KeyChangeKind, StageLogLevel, StageTrial, ValueShape,
};
use verve_ui_kit::{ThemeTokens, mono_font_family, segmented_group, theme_tokens};

use crate::shell::nav::symbol_icon;

use super::{OverrideWorkbenchSheet, WorkbenchPanelTab};

/// Renders a [`ValueShape`] for the trial-run summary (`list of 3`, `map of 2`, `rule`).
pub fn describe_shape(shape: &ValueShape) -> String {
    match shape {
        ValueShape::Scalar(text) => text.clone(),
        ValueShape::List(count) => {
            rust_i18n::t!("profiles.workbench.shape_list", count = count).into_owned()
        }
        ValueShape::Map(count) => {
            rust_i18n::t!("profiles.workbench.shape_map", count = count).into_owned()
        }
    }
}

/// One-line description of a [`KeyChange`]: `list of 2 → list of 3 (+1 −0)`.
pub fn describe_change(change: &KeyChange) -> String {
    let mut text = match (&change.before, &change.after) {
        (Some(before), Some(after)) => {
            format!("{} → {}", describe_shape(before), describe_shape(after))
        }
        (None, Some(after)) => describe_shape(after),
        (Some(before), None) => describe_shape(before),
        (None, None) => String::new(),
    };
    if let Some(ItemDelta {
        added,
        removed,
        changed,
    }) = change.delta
    {
        let delta = if changed > 0 {
            rust_i18n::t!(
                "profiles.workbench.delta_with_changed",
                added = added,
                removed = removed,
                changed = changed
            )
        } else {
            rust_i18n::t!("profiles.workbench.delta", added = added, removed = removed)
        };
        text.push_str(&format!(" ({delta})"));
    }
    text
}

fn line_badge(diag: &CompileDiagnostic) -> String {
    match (diag.line, diag.column) {
        (Some(line), Some(col)) => {
            rust_i18n::t!("profiles.workbench.line_col", line = line, col = col).into_owned()
        }
        (Some(line), None) => {
            rust_i18n::t!("profiles.workbench.line_only", line = line).into_owned()
        }
        _ => rust_i18n::t!("profiles.workbench.line_only", line = 1).into_owned(),
    }
}

fn chip(text: String, bg: Hsla, fg: Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(6.0))
        .bg(bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(text)
}

fn empty_hint(tokens: &ThemeTokens, text: String) -> AnyElement {
    div()
        .py(px(6.0))
        .text_xs()
        .text_color(tokens.on_surface_variant)
        .child(text)
        .into_any_element()
}

impl OverrideWorkbenchSheet {
    pub(super) fn render_output_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let selected_panel = match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => "diagnostics",
            WorkbenchPanelTab::Console => "console",
            WorkbenchPanelTab::TestRun => "test_run",
        };
        let mut panel_items = vec![
            ButtonGroupItem::new(
                "diagnostics",
                rust_i18n::t!(
                    "profiles.workbench.diagnostics_tab",
                    count = self.diagnostics.len() + self.warnings.len()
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
        ];
        if self.active_tab.supports_trial() {
            panel_items.push(ButtonGroupItem::new(
                "test_run",
                rust_i18n::t!(
                    "profiles.workbench.test_run_tab",
                    count = self.trial.as_ref().map_or(0, |t| t.changes.len())
                )
                .into_owned(),
            ));
        }
        let weak_panel = cx.weak_entity();
        let panel_switcher = segmented_group(
            ButtonGroup::connected(
                "workbench-panel-tabs",
                rust_i18n::t!("profiles.workbench.panel_tabs_label").into_owned(),
                panel_items,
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
                        "test_run" => WorkbenchPanelTab::TestRun,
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

        let rows: Vec<AnyElement> = match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => self.diagnostic_rows(&tokens, cx),
            WorkbenchPanelTab::Console => self.console_rows(&tokens, cx),
            WorkbenchPanelTab::TestRun => self.trial_rows(&tokens, cx),
        };

        container.child(
            div()
                .id("workbench-output-scroll")
                .w_full()
                .max_h(px(200.0))
                .overflow_y_scroll()
                .track_scroll(&self.panel_scroll)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(rows),
        )
    }

    fn diagnostic_rows(&self, tokens: &ThemeTokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.diagnostics.is_empty() && self.warnings.is_empty() {
            return vec![empty_hint(
                tokens,
                rust_i18n::t!("profiles.workbench.no_diagnostics").into_owned(),
            )];
        }
        let mut rows = Vec::new();
        for (idx, diag) in self.diagnostics.iter().enumerate() {
            let weak_jump = cx.weak_entity();
            rows.push(
                div()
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
                        el.child(chip(
                            diag.stage.clone(),
                            tokens.error_container,
                            tokens.on_error_container,
                        ))
                    })
                    .child(chip(
                        line_badge(diag),
                        tokens.surface_container_high,
                        tokens.on_surface_variant,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.on_surface)
                            .child(diag.message.clone()),
                    )
                    .into_any_element(),
            );
        }
        // Other overrides that failed and were skipped: informative only (no jump target in
        // this document).
        for (idx, diag) in self.warnings.iter().enumerate() {
            rows.push(
                div()
                    .id(("workbench-skipped-row", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(tokens.surface_container_low)
                    .border_1()
                    .border_color(tokens.outline_variant)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(chip(
                        rust_i18n::t!(
                            "profiles.workbench.skipped_badge",
                            stage = diag.stage.clone()
                        )
                        .into_owned(),
                        tokens.warning_container,
                        tokens.on_warning_container,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.on_surface)
                            .child(diag.to_string()),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    fn console_rows(&self, tokens: &ThemeTokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.console_logs.is_empty() {
            return vec![empty_hint(
                tokens,
                rust_i18n::t!("profiles.workbench.no_console_logs").into_owned(),
            )];
        }
        let mono_font = mono_font_family(cx);
        self.console_logs
            .iter()
            .enumerate()
            .map(|(idx, log)| {
                let (bg, fg) = match log.level {
                    StageLogLevel::Info => (tokens.surface_container_lowest, tokens.on_surface),
                    StageLogLevel::Warning => {
                        (tokens.warning_container, tokens.on_warning_container)
                    }
                    StageLogLevel::Error => (tokens.error_container, tokens.on_error_container),
                };
                div()
                    .id(("workbench-console-row", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(bg)
                    .font_family(mono_font.clone())
                    .text_xs()
                    .text_color(fg)
                    .child(format!("[{}] {}", log.stage, log.message))
                    .into_any_element()
            })
            .collect()
    }

    fn trial_rows(&self, tokens: &ThemeTokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(trial) = self.trial.as_ref() else {
            return vec![empty_hint(
                tokens,
                rust_i18n::t!("profiles.workbench.no_test_run").into_owned(),
            )];
        };
        let mut rows = Vec::new();
        if !trial.skipped_before.is_empty() {
            rows.push(empty_hint(
                tokens,
                rust_i18n::t!(
                    "profiles.workbench.test_run_skipped_before",
                    count = trial.skipped_before.len()
                )
                .into_owned(),
            ));
        }
        if let Some(err) = trial.error.as_ref() {
            rows.push(
                div()
                    .id("workbench-test-run-error")
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(tokens.error_container)
                    .text_xs()
                    .text_color(tokens.on_error_container)
                    .child(err.to_string())
                    .into_any_element(),
            );
            return rows;
        }
        rows.extend(trial_warning_rows(trial, tokens));
        if trial.changes.is_empty() {
            rows.push(empty_hint(
                tokens,
                rust_i18n::t!("profiles.workbench.test_run_no_changes").into_owned(),
            ));
            return rows;
        }
        let mono_font = mono_font_family(cx);
        for (idx, change) in trial.changes.iter().enumerate() {
            let (label, bg, fg) = match change.kind {
                KeyChangeKind::Added => (
                    rust_i18n::t!("profiles.workbench.change_added"),
                    tokens.success_container,
                    tokens.on_success_container,
                ),
                KeyChangeKind::Removed => (
                    rust_i18n::t!("profiles.workbench.change_removed"),
                    tokens.error_container,
                    tokens.on_error_container,
                ),
                KeyChangeKind::Changed => (
                    rust_i18n::t!("profiles.workbench.change_changed"),
                    tokens.secondary_container,
                    tokens.on_secondary_container,
                ),
            };
            rows.push(
                div()
                    .id(("workbench-test-run-row", idx))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(tokens.surface_container_low)
                    .border_1()
                    .border_color(tokens.outline_variant)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(chip(label.into_owned(), bg, fg))
                    .child(
                        div()
                            .flex_none()
                            .font_family(mono_font.clone())
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface)
                            .child(change.key.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(describe_change(change)),
                    )
                    .into_any_element(),
            );
        }
        rows
    }
}

/// Warning-level logs of a trial (ignored changes to app-controlled fields, unmatched deletes).
fn trial_warning_rows(trial: &StageTrial, tokens: &ThemeTokens) -> Vec<AnyElement> {
    trial
        .logs
        .iter()
        .filter(|log| log.level != StageLogLevel::Info)
        .enumerate()
        .map(|(idx, log)| {
            div()
                .id(("workbench-test-run-warning", idx))
                .w_full()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(tokens.warning_container)
                .text_xs()
                .text_color(tokens.on_warning_container)
                .child(log.message.clone())
                .into_any_element()
        })
        .collect()
}
