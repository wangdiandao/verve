//! Local traffic totals and recording controls.
mod details;
mod export;

use details::Breakdown;

use super::{ActivityView, CommandDispatcher, ShellHandle, symbol_icon};
use crate::shell::{ConfirmDialogSpec, SideSheetSpec};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use gpui_material::{Button, ButtonVariant, ControlSize, IconButton, Switch, Text};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{
    UsageHistory, UsageScope,
    config::{UsageBucket, UsageDimension, UsagePeriod},
};
use verve_ui_kit::{SheetBody, SheetFooter, format_bytes, format_unix_datetime, theme_tokens};

struct HistorySheet {
    commands: CommandDispatcher,
    shell: ShellHandle,
    period: UsagePeriod,
    history: Option<UsageHistory>,
    breakdown: Option<Breakdown>,
    busy: bool,
    preview: bool,
}
enum Action {
    Read,
    Record(bool),
    Scope(UsageScope),
    View(Option<UsageDimension>),
    Clear,
}

impl ActivityView {
    /// Read history without changing the recording preference.
    pub fn open_usage_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = cx.new(|_| HistorySheet {
            commands: self.commands.clone(),
            shell: self.shell.clone(),
            period: UsagePeriod::Hour,
            history: None,
            breakdown: None,
            busy: false,
            preview: false,
        });
        sheet.update(cx, |this, cx| {
            this.request(Action::Read, UsagePeriod::Hour, window, cx)
        });
        self.shell.open_sheet(
            SideSheetSpec::new(t!("activity.usage.title").into_owned(), sheet.into())
                .width(px(480.)),
            window,
            cx,
        );
    }
}

impl HistorySheet {
    fn request(
        &mut self,
        action: Action,
        period: UsagePeriod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let dimension = match &action {
            Action::View(next) => *next,
            _ => self.breakdown.as_ref().map(|v| v.dimension),
        };
        let selection = self
            .breakdown
            .as_ref()
            .filter(|_| self.period == period)
            .and_then(Breakdown::selected_start);
        self.busy = true;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let outcome = match action {
                    Action::Read | Action::View(_) => Ok(()),
                    Action::Scope(scope) => commands.set_usage_scope(scope).await,
                    Action::Record(enabled) => commands.set_usage_recording(enabled).await,
                    Action::Clear => commands.clear_usage_history().await,
                };
                if let Err(err) = outcome {
                    commands.notify_core_error(&err);
                }
                let result = commands.usage_history(period).await;
                let breakdown = if let Some(dimension) = dimension
                    && result.is_ok()
                {
                    match commands.usage_details(period, dimension).await {
                        Ok(rows) => Some(Breakdown::new(dimension, rows, selection)),
                        Err(err) => {
                            commands.notify_core_error(&err);
                            None
                        }
                    }
                } else {
                    None
                };
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        this.breakdown = breakdown;
                        match result {
                            Ok(history) => {
                                this.period = period;
                                this.history = Some(history);
                            }
                            Err(err) => {
                                this.history = None;
                                commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }
    fn confirm_clear(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            t!("activity.usage.confirm").into_owned(),
            t!("activity.usage.description").into_owned(),
            t!("activity.usage.clear").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.request(Action::Clear, this.period, window, cx)
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }
}

fn total(b: &UsageBucket) -> u64 {
    b.upload_bytes.saturating_add(b.download_bytes)
}

impl Render for HistorySheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview
            && let Some(history) = &self.history
        {
            return self.render_preview(&history.buckets, cx);
        }
        let tokens = theme_tokens(cx);
        let record = cx.weak_entity();
        let refresh = cx.weak_entity();
        let clear = cx.weak_entity();
        let enabled = self.history.as_ref().is_some_and(|h| h.recording);
        let controls = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                Switch::new(
                    "usage-record",
                    t!("activity.usage.record").into_owned(),
                    enabled,
                )
                .show_label(true)
                .disabled(self.busy || self.history.is_none())
                .on_change(move |value, window, cx| {
                    let _ = record.update(cx, |this, cx| {
                        this.request(Action::Record(value), this.period, window, cx)
                    });
                }),
            )
            .child(
                IconButton::new(
                    "usage-refresh",
                    t!("common.refresh").into_owned(),
                    symbol_icon(Symbol::REFRESH),
                )
                .disabled(self.busy)
                .on_activate(move |window, cx| {
                    let _ = refresh.update(cx, |this, cx| {
                        this.request(Action::Read, this.period, window, cx)
                    });
                }),
            );
        let mut periods = div().flex().gap(px(6.));
        for (id, label, period) in [
            ("usage-hour", t!("activity.usage.hour"), UsagePeriod::Hour),
            ("usage-day", t!("activity.usage.day"), UsagePeriod::Day),
        ] {
            let weak = cx.weak_entity();
            periods = periods.child(
                Button::new(id, label.into_owned())
                    .size(ControlSize::Small)
                    .variant(if period == self.period {
                        ButtonVariant::Filled
                    } else {
                        ButtonVariant::FilledTonal
                    })
                    .disabled(self.busy)
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.request(Action::Read, period, window, cx)
                        });
                    }),
            );
        }
        let mut body = SheetBody::new().child(controls);
        if let Some(h) = &self.history
            && h.recording
        {
            body = body.child(self.permissions(h.scope, cx));
        }
        body = body.child(self.views(cx)).child(periods);
        if self.history.is_none() && !self.busy {
            let pause = cx.weak_entity();
            body = body.child(
                Button::tonal("usage-pause", t!("activity.usage.pause").into_owned()).on_activate(
                    move |window, cx| {
                        let _ = pause.update(cx, |this, cx| {
                            this.request(Action::Record(false), this.period, window, cx)
                        });
                    },
                ),
            );
        }
        if let Some(breakdown) = &self.breakdown {
            body = breakdown.render(body, self.busy, cx);
        } else if let Some(history) = &self.history {
            let rows = &history.buckets;
            if rows.is_empty() {
                body = body.child(Text::title_medium(t!("activity.usage.empty").into_owned()));
            } else {
                let (up, down) = rows.iter().fold((0u64, 0u64), |(u, d), b| {
                    (
                        u.saturating_add(b.upload_bytes),
                        d.saturating_add(b.download_bytes),
                    )
                });
                let scale = rows.iter().map(total).max().unwrap_or(1).max(1) as f32;
                body = body.child(
                    div()
                        .flex()
                        .justify_between()
                        .child(Text::title_medium(format!(
                            "{}  {}",
                            t!("activity.usage.up"),
                            format_bytes(up)
                        )))
                        .child(Text::title_medium(format!(
                            "{}  {}",
                            t!("activity.usage.down"),
                            format_bytes(down)
                        ))),
                );
                for b in rows.iter().rev() {
                    let mut row = div().flex().flex_col().gap(px(7.)).child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(Text::body_medium(format_unix_datetime(b.start_unix_secs)))
                            .child(Text::label_large(format!(
                                "↑ {}    ↓ {}",
                                format_bytes(b.upload_bytes),
                                format_bytes(b.download_bytes)
                            ))),
                    );
                    row = row.child(
                        div()
                            .h(px(6.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(tokens.surface_container_highest)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(total(b) as f32 / scale))
                                    .rounded_full()
                                    .bg(tokens.primary),
                            ),
                    );
                    if b.gaps > 0 {
                        row = row.child(Text::label_large(format!(
                            "{}  {}",
                            t!("activity.usage.gap"),
                            b.gaps
                        )));
                    }
                    body = body.child(row);
                }
            }
        }
        let preview = cx.weak_entity();
        let mut footer = SheetFooter::new().child(
            Button::new("usage-clear", t!("activity.usage.clear").into_owned())
                .variant(ButtonVariant::Text)
                .disabled(self.busy || self.history.is_none())
                .on_activate(move |window, cx| {
                    let _ = clear.update(cx, |this, cx| this.confirm_clear(window, cx));
                }),
        );
        if self.breakdown.is_none() {
            footer = footer.child(
                Button::tonal("usage-preview", t!("activity.usage.preview").into_owned())
                    .disabled(
                        self.busy || self.history.as_ref().is_none_or(|h| h.buckets.is_empty()),
                    )
                    .on_activate(move |_, cx| {
                        let _ = preview.update(cx, |this, cx| {
                            this.preview = true;
                            cx.notify();
                        });
                    }),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("usage-history")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(footer)
    }
}
