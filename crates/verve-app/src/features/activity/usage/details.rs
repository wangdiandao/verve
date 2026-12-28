//! Independent recording permissions and per-interval traffic rankings.
use super::{Action, HistorySheet, symbol_icon};
use gpui::{Context, Div, ParentElement, Styled, div, px};
use gpui_material::{Button, ButtonVariant, ControlSize, IconButton, Switch, Text};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use std::{cmp::Reverse, collections::BTreeMap};
use verve_core::{
    UsageScope,
    config::{UsageDetailBucket, UsageDimension},
};
use verve_ui_kit::{SheetBody, format_bytes, format_unix_datetime};

impl HistorySheet {
    pub(super) fn permissions(&self, scope: UsageScope, cx: &Context<Self>) -> Div {
        let mut row = div().flex().flex_wrap().gap(px(12.));
        for (dimension, id, label, checked) in [
            (
                UsageDimension::Process,
                "usage-record-processes",
                t!("activity.usage.record_processes"),
                scope.processes,
            ),
            (
                UsageDimension::Domain,
                "usage-record-domains",
                t!("activity.usage.record_domains"),
                scope.domains,
            ),
        ] {
            let weak = cx.weak_entity();
            row = row.child(
                Switch::new(id, label.into_owned(), checked)
                    .show_label(true)
                    .disabled(self.busy)
                    .on_change(move |value, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let Some(h) = this.history.as_ref().filter(|h| h.recording) else {
                                return;
                            };
                            let mut next = h.scope;
                            match dimension {
                                UsageDimension::Process => next.processes = value,
                                UsageDimension::Domain => next.domains = value,
                            }
                            this.request(Action::Scope(next), this.period, window, cx);
                        });
                    }),
            );
        }
        row
    }

    pub(super) fn views(&self, cx: &Context<Self>) -> Div {
        let selected = self.breakdown.as_ref().map(|list| list.dimension);
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for (id, label, dimension) in [
            ("usage-totals", t!("activity.usage.totals"), None),
            (
                "usage-processes",
                t!("activity.usage.processes"),
                Some(UsageDimension::Process),
            ),
            (
                "usage-domains",
                t!("activity.usage.domains"),
                Some(UsageDimension::Domain),
            ),
        ] {
            let weak = cx.weak_entity();
            row = row.child(
                Button::new(id, label.into_owned())
                    .size(ControlSize::Small)
                    .variant(if selected == dimension {
                        ButtonVariant::Filled
                    } else {
                        ButtonVariant::FilledTonal
                    })
                    .disabled(self.busy || self.history.is_none())
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.request(Action::View(dimension), this.period, window, cx)
                        });
                    }),
            );
        }
        row
    }
}

pub(super) struct Breakdown {
    pub(super) dimension: UsageDimension,
    intervals: Vec<(i64, Vec<UsageDetailBucket>)>,
    index: usize,
}

impl Breakdown {
    pub(super) fn selected_start(&self) -> Option<i64> {
        self.intervals.get(self.index).map(|(start, _)| *start)
    }

    pub(super) fn new(
        dimension: UsageDimension,
        rows: Vec<UsageDetailBucket>,
        selection: Option<i64>,
    ) -> Self {
        let mut grouped = BTreeMap::<i64, Vec<_>>::new();
        for row in rows {
            grouped.entry(row.start_unix_secs).or_default().push(row);
        }
        let intervals: Vec<_> = grouped
            .into_iter()
            .map(|(start, mut rows)| {
                rows.sort_by_key(|row| {
                    Reverse(u128::from(row.upload_bytes) + u128::from(row.download_bytes))
                });
                (start, rows)
            })
            .collect();
        Self {
            dimension,
            index: selection
                .and_then(|time| {
                    intervals
                        .binary_search_by_key(&time, |(start, _)| *start)
                        .ok()
                })
                .unwrap_or_else(|| intervals.len().saturating_sub(1)),
            intervals,
        }
    }

    pub(super) fn render(
        &self,
        mut body: SheetBody,
        busy: bool,
        cx: &Context<HistorySheet>,
    ) -> SheetBody {
        let Some((start, rows)) = self.intervals.get(self.index) else {
            return body.child(Text::title_medium(t!("activity.usage.empty").into_owned()));
        };
        let arrow = |forward: bool| {
            let (id, name, icon, next) = if forward {
                (
                    "usage-next",
                    t!("activity.usage.next"),
                    Symbol::CHEVRON_RIGHT,
                    (self.index + 1 < self.intervals.len()).then_some(self.index + 1),
                )
            } else {
                (
                    "usage-previous",
                    t!("activity.usage.previous"),
                    Symbol::CHEVRON_LEFT,
                    self.index.checked_sub(1),
                )
            };
            let weak = cx.weak_entity();
            IconButton::new(id, name.into_owned(), symbol_icon(icon))
                .disabled(busy || next.is_none())
                .on_activate(move |_, cx| {
                    let _ = weak.update(cx, |sheet, cx| {
                        if let (Some(list), Some(next)) = (&mut sheet.breakdown, next) {
                            list.index = next;
                            cx.notify();
                        }
                    });
                })
        };
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(arrow(false))
                .child(Text::title_medium(format_unix_datetime(*start)))
                .child(arrow(true)),
        );
        let (up, down) = rows.iter().fold((0u64, 0u64), |(u, d), row| {
            (
                u.saturating_add(row.upload_bytes),
                d.saturating_add(row.download_bytes),
            )
        });
        body = body.child(
            div()
                .flex()
                .justify_between()
                .flex_wrap()
                .child(Text::title_medium(
                    t!("activity.usage.observed").into_owned(),
                ))
                .child(Text::title_medium(format!(
                    "↑ {}    ↓ {}",
                    format_bytes(up),
                    format_bytes(down)
                ))),
        );
        for row in rows {
            let label = row
                .label
                .clone()
                .unwrap_or_else(|| t!("activity.usage.other").into_owned());
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(6.))
                    .child(Text::body_medium(label).wrap())
                    .child(Text::label_large(format!(
                        "↑ {}    ↓ {}",
                        format_bytes(row.upload_bytes),
                        format_bytes(row.download_bytes)
                    ))),
            );
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_nonempty_interval_ranks_observations_without_combining_intervals() {
        let row = |start, label: Option<&str>, up, down| UsageDetailBucket {
            start_unix_secs: start,
            label: label.map(String::from),
            upload_bytes: up,
            download_bytes: down,
        };
        let list = Breakdown::new(
            UsageDimension::Domain,
            vec![
                row(7200, Some("example.org"), 4, 2),
                row(0, Some("example.org"), 20, 30),
                row(7200, None, 1, 9),
            ],
            None,
        );
        let (start, latest) = &list.intervals[list.index];
        assert_eq!(*start, 7200);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0].label, None);
        assert_eq!(latest[1].upload_bytes, 4);
        assert_eq!(list.intervals[0].1[0].upload_bytes, 20);
        let refreshed = Breakdown::new(
            UsageDimension::Domain,
            vec![row(7200, None, 1, 2), row(10800, None, 3, 4)],
            list.selected_start(),
        );
        assert_eq!(refreshed.selected_start(), Some(7200));
    }
}
