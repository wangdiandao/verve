//! Workbench bottom output panel: collapsible Diagnostics list with jump-to-line,
//! recessed `StageLog` colored Script Console, and tonal Trial Run diff summary with
//! zero explanatory paragraphs (Concept C "Editorial Sanctuary").

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{Button, ButtonVariant, ControlSize, Scrollbar, Text, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::compiler::{
    AuthorityImpact, AuthorityOwner, CompileDiagnostic, IgnoredFieldChange, ItemDelta, KeyChange,
    KeyChangeKind, StageLogLevel, StageTrial, ValueShape,
};
use verve_ui_kit::{
    CollapsibleColors, EmptyCanvas, ModeButtonGroup, ModeOption, SegmentedGroup, SegmentedRow,
    ThemeTokens, TonalPill, TonalPillTone, editorial_collapsible, mono_font_family, theme_tokens,
};

use crate::shell::nav::{symbol_icon, symbol_icon_filled};

use super::{
    OverrideWorkbenchSheet, WorkbenchBusyAction, WorkbenchPanelTab, format_ignored_change_message,
    localize_authority_owner,
};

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

fn quiet_state(text: String) -> AnyElement {
    div()
        .w_full()
        .py(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .child(Text::label_large(text).color(ColorRole::OnSurfaceVariant))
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
        let mut panel_options = vec![
            ModeOption::new(
                "diagnostics",
                rust_i18n::t!(
                    "profiles.workbench.diagnostics_tab",
                    count =
                        self.diagnostics.len() + self.warnings.len() + self.ignored_changes.len()
                )
                .into_owned(),
            ),
            ModeOption::new(
                "console",
                rust_i18n::t!(
                    "profiles.workbench.console_tab",
                    count = self.console_logs.len()
                )
                .into_owned(),
            ),
        ];
        if self.active_tab.supports_trial() {
            panel_options.push(ModeOption::new(
                "test_run",
                rust_i18n::t!(
                    "profiles.workbench.test_run_tab",
                    count = self.trial.as_ref().map_or(0, |t| t.changes.len())
                )
                .into_owned(),
            ));
        }

        let weak_panel = cx.weak_entity();
        let panel_switcher = ModeButtonGroup::new(
            "workbench-panel-tabs",
            rust_i18n::t!("profiles.workbench.panel_tabs_label").into_owned(),
            panel_options,
        )
        .selected(selected_panel)
        .size(ControlSize::ExtraSmall)
        .on_change(move |selected, _, cx| {
            let next = match selected.as_ref() {
                "console" => WorkbenchPanelTab::Console,
                "test_run" => WorkbenchPanelTab::TestRun,
                _ => WorkbenchPanelTab::Diagnostics,
            };
            let _ = weak_panel.update(cx, |this, cx| {
                this.set_panel_tab(next, cx);
            });
        });

        let weak_toggle = cx.weak_entity();
        let panel_title = rust_i18n::t!("profiles.workbench.panel_tabs_label").into_owned();

        let body: AnyElement = match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => self.diagnostic_content(cx),
            WorkbenchPanelTab::Console => self.console_content(&tokens, cx),
            WorkbenchPanelTab::TestRun => self.trial_content(&tokens, cx),
        };

        let scroll_content = div()
            .relative()
            .w_full()
            .child(
                div()
                    .id("workbench-output-scroll")
                    .w_full()
                    .max_h(px(220.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.panel_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(body),
            )
            .child(Scrollbar::vertical(
                "workbench-output-scrollbar",
                &self.panel_scroll,
            ));

        let mut panel =
            editorial_collapsible("workbench-output-panel", panel_title, self.panel_open)
                .header_content(
                    div()
                        .id("workbench-panel-tabs-wrap")
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(panel_switcher),
                )
                .colors(CollapsibleColors {
                    container: Some(tokens.surface_container),
                    icon: Some(tokens.on_surface_variant),
                    ..Default::default()
                })
                .content_padding(LogicalEdges::new(0.0, 10.0, 10.0, 10.0))
                .on_open_change(move |open, _, cx| {
                    let _ = weak_toggle.update(cx, |this, cx| {
                        if this.panel_open != open {
                            this.toggle_panel(cx);
                        }
                    });
                })
                .content(scroll_content);

        if self.panel_tab == WorkbenchPanelTab::Console && !self.console_logs.is_empty() {
            let weak_clear = cx.weak_entity();
            panel = panel.trailing(
                div()
                    .id("workbench-clear-console-wrap")
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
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
                    ),
            );
        }

        div().w_full().flex_none().child(panel)
    }

    fn diagnostic_content(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.diagnostics.is_empty()
            && self.warnings.is_empty()
            && self.ignored_changes.is_empty()
        {
            return quiet_state(rust_i18n::t!("profiles.workbench.no_diagnostics").into_owned());
        }
        let mut group = SegmentedGroup::new();
        for (idx, diag) in self.diagnostics.iter().enumerate() {
            let weak_jump = cx.weak_entity();
            group = group.row(
                SegmentedRow::new()
                    .id(("workbench-diagnostic-row", idx))
                    .padding_x(px(14.0))
                    .padding_y(px(10.0))
                    .on_click(move |window, cx| {
                        let _ = weak_jump.update(cx, |this, cx| {
                            this.jump_to_diagnostic(idx, window, cx);
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .when(!diag.stage.is_empty(), |el| {
                                el.child(
                                    TonalPill::new(diag.stage.clone()).tone(TonalPillTone::Error),
                                )
                            })
                            .child(TonalPill::new(line_badge(diag)).tone(TonalPillTone::Neutral))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::body_small(diag.message.clone())
                                        .wrap()
                                        .color(ColorRole::OnSurface),
                                ),
                            ),
                    ),
            );
        }

        // App-controlled field edits attempted by this override stage: clickable jump-to-line
        // warnings that do not block saving.
        let mono_font = mono_font_family(cx);
        for (idx, entry) in self.ignored_changes.iter().enumerate() {
            let weak_jump = cx.weak_entity();
            let line_label = rust_i18n::t!(
                "profiles.workbench.line_only",
                line = entry.line.unwrap_or(1).max(1)
            )
            .into_owned();
            group = group.row(
                SegmentedRow::new()
                    .id(("workbench-ignored-row", idx))
                    .padding_x(px(14.0))
                    .padding_y(px(10.0))
                    .on_click(move |window, cx| {
                        let _ = weak_jump.update(cx, |this, cx| {
                            this.jump_to_ignored_change(idx, window, cx);
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                TonalPill::new(localize_authority_owner(entry.owner))
                                    .tone(TonalPillTone::Warning),
                            )
                            .child(TonalPill::new(line_label).tone(TonalPillTone::Neutral))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font.clone())
                                    .text_sm()
                                    .child(entry.path.clone()),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::body_small(format_ignored_change_message(entry))
                                        .wrap()
                                        .color(ColorRole::OnSurfaceVariant),
                                ),
                            ),
                    ),
            );
        }

        // Other overrides that failed and were skipped: informative only (no jump target in
        // this document).
        for (idx, diag) in self.warnings.iter().enumerate() {
            group = group.row(
                SegmentedRow::new()
                    .id(("workbench-skipped-row", idx))
                    .padding_x(px(14.0))
                    .padding_y(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                TonalPill::new(
                                    rust_i18n::t!(
                                        "profiles.workbench.skipped_badge",
                                        stage = diag.stage.clone()
                                    )
                                    .into_owned(),
                                )
                                .tone(TonalPillTone::Warning),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::body_small(diag.to_string())
                                        .wrap()
                                        .color(ColorRole::OnSurface),
                                ),
                            ),
                    ),
            );
        }
        group.into_any_element()
    }

    fn console_content(&self, tokens: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        if self.console_logs.is_empty() {
            return quiet_state(rust_i18n::t!("profiles.workbench.no_console_logs").into_owned());
        }
        let mono_font = mono_font_family(cx);
        let rows = self.console_logs.iter().enumerate().map(|(idx, log)| {
            let (row_bg, fg, stage_tone) = match log.level {
                StageLogLevel::Info => (
                    tokens.surface_container_low,
                    tokens.on_surface,
                    TonalPillTone::Primary,
                ),
                StageLogLevel::Warning => (
                    tokens.warning_container,
                    tokens.on_warning_container,
                    TonalPillTone::Warning,
                ),
                StageLogLevel::Error => (
                    tokens.error_container,
                    tokens.on_error_container,
                    TonalPillTone::Error,
                ),
            };
            div()
                .id(("workbench-console-row", idx))
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(12.0))
                .bg(row_bg)
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(TonalPill::new(log.stage.clone()).tone(stage_tone))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono_font.clone())
                        .text_sm()
                        .text_color(fg)
                        .child(log.message.clone()),
                )
        });

        div()
            .w_full()
            .p(px(8.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_lowest)
            .flex()
            .flex_col()
            .gap(px(5.0))
            .children(rows)
            .into_any_element()
    }

    fn trial_content(&self, tokens: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(trial) = self.trial.as_ref() else {
            let weak_trial = cx.weak_entity();
            let trial_label = rust_i18n::t!("profiles.workbench.test_run_btn").into_owned();
            let running = self.busy_action == WorkbenchBusyAction::TrialRunning;
            let disabled = self.busy || self.loading;
            return EmptyCanvas::new(
                rust_i18n::t!("profiles.workbench.test_run_empty_title").into_owned(),
            )
            .icon(symbol_icon(Symbol::SCIENCE).size(px(28.0)))
            .action(
                Button::new("workbench-empty-test-run-btn", trial_label)
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::FilledTonal)
                    .leading_icon(symbol_icon(Symbol::SCIENCE))
                    .loading(running)
                    .disabled(disabled && !running)
                    .on_activate(move |window, cx| {
                        let _ = weak_trial.update(cx, |this, cx| {
                            this.run_trial(window, cx);
                        });
                    }),
            )
            .into_any_element();
        };

        let mut col = div().w_full().flex().flex_col().gap(px(8.0));

        if !trial.skipped_before.is_empty() {
            col = col.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(14.0))
                    .bg(tokens.warning_container)
                    .text_color(tokens.on_warning_container)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(tokens.warning)
                            .child(symbol_icon_filled(Symbol::WARNING).size(px(16.0))),
                    )
                    .child(
                        Text::label_medium(
                            rust_i18n::t!(
                                "profiles.workbench.test_run_skipped_before",
                                count = trial.skipped_before.len()
                            )
                            .into_owned(),
                        )
                        .emphasized(true)
                        .color_override(tokens.on_warning_container),
                    ),
            );
        }

        if let Some(err) = trial.error.as_ref() {
            return col
                .child(
                    div()
                        .id("workbench-test-run-error")
                        .w_full()
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(16.0))
                        .bg(tokens.error_container)
                        .text_color(tokens.on_error_container)
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_none()
                                .pt(px(1.0))
                                .text_color(tokens.error)
                                .child(symbol_icon_filled(Symbol::ERROR).size(px(16.0))),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Text::body_small(err.to_string())
                                    .wrap()
                                    .color_override(tokens.on_error_container),
                            ),
                        ),
                )
                .into_any_element();
        }

        let warning_rows = trial_warning_rows(trial, tokens);
        if !warning_rows.is_empty() {
            col = col.children(warning_rows);
        }

        if trial.changes.is_empty() {
            return col
                .child(quiet_state(
                    rust_i18n::t!("profiles.workbench.test_run_no_changes").into_owned(),
                ))
                .into_any_element();
        }

        let mono_font = mono_font_family(cx);
        let mut group = SegmentedGroup::new();
        for (idx, change) in trial.changes.iter().enumerate() {
            let (label, tone) = match change.kind {
                KeyChangeKind::Added => (
                    rust_i18n::t!("profiles.workbench.change_added"),
                    TonalPillTone::Success,
                ),
                KeyChangeKind::Removed => (
                    rust_i18n::t!("profiles.workbench.change_removed"),
                    TonalPillTone::Error,
                ),
                KeyChangeKind::Changed => (
                    rust_i18n::t!("profiles.workbench.change_changed"),
                    TonalPillTone::Secondary,
                ),
            };
            let authority_badge = match change.authority_impact {
                AuthorityImpact::None => None,
                AuthorityImpact::Full => {
                    Some(rust_i18n::t!("profiles.workbench.authority_full_badge").into_owned())
                }
                AuthorityImpact::Partial => {
                    Some(rust_i18n::t!("profiles.workbench.authority_partial_badge").into_owned())
                }
            };
            let authority_tooltip = authority_badge
                .as_ref()
                .map(|_| format_authority_tooltip(change, &trial.ignored_changes));
            group = group.row(
                SegmentedRow::new()
                    .id(("workbench-test-run-row", idx))
                    .padding_x(px(14.0))
                    .padding_y(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(TonalPill::new(label.into_owned()).tone(tone))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font.clone())
                                    .text_sm()
                                    .text_color(tokens.on_surface)
                                    .child(change.key.clone()),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::body_small(describe_change(change))
                                        .color(ColorRole::OnSurfaceVariant),
                                ),
                            )
                            .when_some(authority_badge, |el, badge_label| {
                                let tip = authority_tooltip.clone().unwrap_or_default();
                                el.child(Tooltip::plain(
                                    ("workbench-test-run-authority-tip", idx),
                                    TonalPill::new(badge_label).tone(TonalPillTone::Warning),
                                    tip,
                                ))
                            }),
                    ),
            );
        }

        col.child(group).into_any_element()
    }
}

/// Formats a concise tooltip listing owning settings categories and effective values for the
/// ignored paths under `change`.
fn format_authority_tooltip(change: &KeyChange, ignored: &[IgnoredFieldChange]) -> String {
    let lines: Vec<String> = change
        .ignored_paths
        .iter()
        .map(|path| {
            if let Some(entry) = ignored.iter().find(|e| &e.path == path) {
                let owner = localize_authority_owner(entry.owner);
                if let Some(effective) = entry.effective.as_ref() {
                    rust_i18n::t!(
                        "profiles.workbench.authority_tooltip_line",
                        path = path,
                        owner = owner,
                        effective = describe_shape(effective)
                    )
                    .into_owned()
                } else if matches!(
                    entry.owner,
                    AuthorityOwner::Network | AuthorityOwner::ExternalController
                ) {
                    rust_i18n::t!(
                        "profiles.workbench.authority_tooltip_stripped",
                        path = path,
                        owner = owner
                    )
                    .into_owned()
                } else {
                    rust_i18n::t!(
                        "profiles.workbench.authority_tooltip_generic",
                        path = path,
                        owner = owner
                    )
                    .into_owned()
                }
            } else {
                path.clone()
            }
        })
        .collect();
    lines.join("\n")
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
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(14.0))
                .bg(tokens.warning_container)
                .text_color(tokens.on_warning_container)
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .pt(px(1.0))
                        .text_color(tokens.warning)
                        .child(symbol_icon_filled(Symbol::WARNING).size(px(16.0))),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Text::label_medium(log.message.clone())
                            .wrap()
                            .color_override(tokens.on_warning_container),
                    ),
                )
                .into_any_element()
        })
        .collect()
}
