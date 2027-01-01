//! Shared endpoint evidence for system and resolved-node diagnostics.
use crate::bridge::CommandDispatcher;
use gpui::{
    App, Context, Entity, IntoElement, ParentElement, Render, Styled, Task, Window, div, px,
};
use gpui_material::{Button, ControlSize, Text};
use rust_i18n::t;
use std::time::Duration;
use verve_core::{
    ProbeStage, StageResult, TargetProbeOutcome as Outcome,
    service_probe::{Evidence, Report, Service},
};
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, TonalPill, TonalPillTone as Tone, format_unix_datetime,
};

pub(super) fn selector(
    check: Option<&Entity<Check>>,
    cx: &App,
    choose: impl Fn(Option<Service>, &mut App) + Clone + 'static,
) -> gpui::Div {
    let current = check.map(|c| c.read(cx).service);
    let mut bar = div().flex().flex_wrap().gap(px(4.)).w_full();
    for item in std::iter::once(None).chain(Service::ALL.map(Some)) {
        let (id, title) = match item {
            Some(service) => (service.name(), service.name().to_owned()),
            None => ("custom", t!("service_check.custom").into_owned()),
        };
        let active = item == current;
        let id = gpui::SharedString::from(format!("service-{id}"));
        let button = if active {
            Button::tonal(id, title)
        } else {
            Button::text(id, title)
        };
        let choose = choose.clone();
        bar = bar.child(button.size(ControlSize::Small).on_activate(move |_, cx| {
            if !active {
                choose(item, cx);
            }
        }));
    }
    bar
}

enum State {
    Idle,
    Running { _task: Task<()> },
    Failed,
    Done(Report),
}

pub(super) struct Check {
    service: Service,
    commands: CommandDispatcher,
    node: Option<String>,
    timeout: Duration,
    state: State,
}

impl Check {
    pub(super) fn new(
        service: Service,
        commands: CommandDispatcher,
        node: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            service,
            commands,
            node,
            timeout,
            state: State::Idle,
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, State::Running { .. }) {
            self.state = State::Idle;
        } else {
            let bus = self.commands.bus().clone();
            let (service, node, timeout) = (self.service, self.node.clone(), self.timeout);
            let task = cx.spawn(async move |weak, cx| {
                let reply = bus.probe_service(service, node, timeout).await;
                let _ = weak.update(cx, |this, cx| {
                    this.state = reply.map_or(State::Failed, State::Done);
                    cx.notify();
                });
            });
            self.state = State::Running { _task: task };
        }
        cx.notify();
    }
}

fn stage_name(stage: ProbeStage) -> &'static str {
    match stage {
        ProbeStage::Dns => "DNS",
        ProbeStage::Tcp => "TCP",
        ProbeStage::Tls => "TLS",
        ProbeStage::Http => "HTTP",
    }
}

fn status(code: u16) -> (String, Tone) {
    let label = match code {
        200..=299 => return (format!("HTTP {code}"), Tone::Success),
        301 | 302 | 303 | 307 | 308 => t!("service_check.redirect"),
        403 => t!("service_check.restricted"),
        405 => t!("service_check.method"),
        429 => t!("service_check.limited"),
        _ => return (format!("HTTP {code}"), Tone::Warning),
    };
    (format!("{code} · {label}"), Tone::Warning)
}

fn evidence(result: &Evidence) -> (String, Tone) {
    let text = match result {
        Evidence::System {
            status: Some(code), ..
        } => return status(*code),
        Evidence::System { stages, .. } => {
            if let Some((stage, outcome)) = stages.last() {
                let name = stage_name(*stage);
                match outcome {
                    StageResult::Timeout(_) => {
                        return (
                            format!(
                                "{name} · {}",
                                t!("settings.maintenance.network_check.timeout")
                            ),
                            Tone::Warning,
                        );
                    }
                    StageResult::Failed(_) => {
                        return (
                            format!(
                                "{name} · {}",
                                t!("settings.maintenance.network_check.failed")
                            ),
                            Tone::Error,
                        );
                    }
                    _ => {}
                }
            }
            t!("service_check.unknown")
        }
        Evidence::Node(Outcome::Measured { delay_ms }) => {
            return (format!("{delay_ms} ms"), Tone::Success);
        }
        Evidence::Node(Outcome::Failed) => {
            return (
                t!("settings.maintenance.network_check.failed").into_owned(),
                Tone::Error,
            );
        }
        Evidence::Node(Outcome::Timeout) => t!("settings.maintenance.network_check.timeout"),
        Evidence::Busy | Evidence::Node(Outcome::Busy) => t!("proxies.details.busy"),
        Evidence::Stale | Evidence::Node(Outcome::Stale) => t!("proxies.details.changed"),
        Evidence::Node(Outcome::Unavailable) => t!("proxies.details.offline"),
    };
    (text.into_owned(), Tone::Warning)
}

fn pair(label: String, value: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(Text::body_medium(label))
        .child(value)
}

fn endpoint(host: &str, result: Option<&Evidence>) -> SegmentedRow {
    let mut row = div().w_full().flex().flex_col().gap(px(6.));
    if let Some(result) = result {
        let (text, tone) = evidence(result);
        row = row.child(pair(host.into(), TonalPill::new(text).tone(tone)));
        if let Evidence::System { stages, .. } = result
            && !stages.is_empty()
        {
            let mut times = div().flex().flex_wrap().gap(px(12.));
            for (stage, outcome) in stages {
                let (StageResult::Completed(elapsed)
                | StageResult::Timeout(elapsed)
                | StageResult::Failed(elapsed)) = outcome;
                let ms = elapsed.as_millis();
                let time = if ms == 0 {
                    "<1".to_owned()
                } else {
                    ms.to_string()
                };
                times = times.child(Text::body_medium(format!(
                    "{} {time} ms",
                    stage_name(*stage)
                )));
            }
            row = row.child(times);
        }
    } else {
        row = row.child(Text::body_medium(host.to_owned()));
    }
    SegmentedRow::new()
        .padding_x(px(14.))
        .padding_y(px(10.))
        .child(row)
}

impl Render for Check {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let action = if matches!(self.state, State::Running { .. }) {
            Button::tonal("service-cancel", t!("common.cancel").into_owned())
        } else {
            Button::filled("service-run", t!("proxies.details.run").into_owned())
        }
        .size(ControlSize::Small)
        .on_activate(move |_, cx| {
            let _ = weak.update(cx, |this, cx| this.toggle(cx));
        });
        let route = match &self.node {
            Some(node) => format!("{} · {node}", t!("service_check.node")),
            None => t!("service_check.system").into_owned(),
        };
        let mut body = div().w_full().flex().flex_col().gap(px(8.)).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().truncate().child(route))
                .child(action),
        );
        let report = match &self.state {
            State::Done(report) => {
                // A rejected or invalidated batch has no usable response count.
                if let Some(
                    first @ (Evidence::Busy
                    | Evidence::Stale
                    | Evidence::Node(Outcome::Unavailable | Outcome::Busy | Outcome::Stale)),
                ) = report.results.first()
                    && report.results.iter().all(|r| r == first)
                {
                    let (message, tone) = evidence(first);
                    body = body.child(pair(
                        format_unix_datetime(report.tested_at_unix_secs),
                        TonalPill::new(message).tone(tone),
                    ));
                    None
                } else {
                    Some(report)
                }
            }
            State::Failed => {
                body = body.child(Text::body_medium(t!("proxies.delay.error").into_owned()));
                None
            }
            State::Running { .. } => {
                body = body.child(Text::body_medium(
                    t!("proxies.details.running").into_owned(),
                ));
                None
            }
            State::Idle => None,
        };
        let mut group = SegmentedGroup::new();
        for (index, host) in self.service.hosts().iter().enumerate() {
            group = group.row(endpoint(host, report.and_then(|r| r.results.get(index))));
        }
        body = body.child(group);
        if let Some(report) = report {
            let label = if report.node.is_some() {
                t!("service_check.measured")
            } else {
                t!("service_check.responses")
            };
            let count = report
                .results
                .iter()
                .filter(|r| {
                    matches!(
                        r,
                        Evidence::System {
                            status: Some(_),
                            ..
                        } | Evidence::Node(Outcome::Measured { .. })
                    )
                })
                .count();
            body = body
                .child(pair(
                    label.into_owned(),
                    Text::body_medium(format!("{count} / {}", self.service.hosts().len())),
                ))
                .child(pair(
                    t!("service_check.access").into_owned(),
                    TonalPill::new(t!("service_check.unknown").into_owned()).tone(Tone::Neutral),
                ))
                .child(pair(
                    t!("service_check.time").into_owned(),
                    Text::body_medium(format_unix_datetime(report.tested_at_unix_secs)),
                ));
        }
        body
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_keeps_http_codes_failure_stages_and_node_latency_distinct() {
        for code in [200, 302, 403, 429, 503] {
            let result = Evidence::System {
                status: Some(code),
                stages: Vec::new(),
            };
            assert!(evidence(&result).0.contains(&code.to_string()));
        }
        assert!(status(405).0.contains("HEAD"));
        let timeout = Evidence::System {
            status: None,
            stages: vec![(
                ProbeStage::Tls,
                StageResult::Timeout(Duration::from_secs(1)),
            )],
        };
        assert!(evidence(&timeout).0.starts_with("TLS"));
        assert_eq!(
            evidence(&Evidence::Node(Outcome::Measured { delay_ms: 42 })).0,
            "42 ms"
        );
    }
}
