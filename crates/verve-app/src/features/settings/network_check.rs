//! On-demand diagnostics. The sheet owns both the target and the cancellable request.
use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Task, Window, div, px,
};
use gpui_material::{
    Button, ControlSize, Scrollbar, Text, TextField, TextFieldEvent, TextFieldState,
};
use rust_i18n::t;
use verve_core::{ProbeStage, ProbeTarget, StageResult, SystemProbeReport};
use verve_ui_kit::{SegmentedGroup, SegmentedRow, SheetBody, TonalPill, TonalPillTone};

use crate::bridge::CommandDispatcher;

pub(super) struct NetworkCheck {
    commands: CommandDispatcher,
    service: Option<Entity<crate::features::service_check::Check>>,
    input: Entity<TextFieldState>,
    focus_on_open: bool,
    state: State,
    scroll: ScrollHandle,
    _events: Subscription,
}

enum State {
    Idle,
    Running {
        _task: Task<()>,
    },
    Error(String),
    Response {
        stages: Vec<(ProbeStage, StageResult)>,
        status: Option<u16>,
    },
}

impl NetworkCheck {
    pub(super) fn new(
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextFieldState::new(window, cx).placeholder("https://"));
        let events =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &TextFieldEvent, _, cx| match event {
                    TextFieldEvent::Change => {
                        this.state = State::Idle;
                        cx.notify();
                    }
                    TextFieldEvent::PressEnter { .. } => this.start(cx),
                    _ => {}
                },
            );
        Self {
            commands,
            service: None,
            input,
            focus_on_open: true,
            state: State::Idle,
            scroll: ScrollHandle::new(),
            _events: events,
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.service.is_some() || matches!(self.state, State::Running { .. }) {
            return;
        }
        let url = self.input.read(cx).value().trim().to_owned();
        if ProbeTarget::parse(&url).is_err() {
            self.state = State::Error(t!("proxies.details.invalid").into_owned());
            cx.notify();
            return;
        }
        let bus = self.commands.bus().clone();
        let task = cx.spawn(async move |this, cx| {
            let result = bus.diagnose_target(&url, Duration::from_secs(10)).await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(SystemProbeReport::Attempted { stages, status, .. }) => {
                        State::Response { stages, status }
                    }
                    Ok(SystemProbeReport::Busy) => {
                        State::Error(t!("proxies.details.busy").into_owned())
                    }
                    Ok(SystemProbeReport::Cancelled) => State::Idle,
                    Err(_) => State::Error(t!("proxies.delay.error").into_owned()),
                };
                cx.notify();
            });
        });
        self.state = State::Running { _task: task };
        cx.notify();
    }

    fn stage(&self, stage: ProbeStage, label: &str) -> SegmentedRow {
        let mut row = div()
            .flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(Text::body_medium(label.to_owned()));
        if let State::Response { stages, status } = &self.state {
            let result = stages.iter().find(|(key, _)| *key == stage);
            let (text, tone) = match result {
                Some((_, StageResult::Completed(elapsed))) => {
                    let mut text = timing(*elapsed);
                    let mut tone = TonalPillTone::Success;
                    if let (ProbeStage::Http, Some(code)) = (stage, status) {
                        text = format!("{code} · {text}");
                        tone = match code {
                            200..=299 => TonalPillTone::Success,
                            300..=399 => TonalPillTone::Info,
                            _ => TonalPillTone::Warning,
                        };
                    }
                    (text, tone)
                }
                Some((_, StageResult::Failed(elapsed))) => (
                    format!(
                        "{} · {}",
                        t!("settings.maintenance.network_check.failed"),
                        timing(*elapsed)
                    ),
                    TonalPillTone::Error,
                ),
                Some((_, StageResult::Timeout(elapsed))) => (
                    format!(
                        "{} · {}",
                        t!("settings.maintenance.network_check.timeout"),
                        timing(*elapsed)
                    ),
                    TonalPillTone::Warning,
                ),
                None if stages.iter().any(|(key, _)| {
                    matches!(
                        (stage, key),
                        (ProbeStage::Dns, ProbeStage::Tcp) | (ProbeStage::Tls, ProbeStage::Http)
                    )
                }) =>
                {
                    (
                        t!("settings.maintenance.network_check.skipped").into_owned(),
                        TonalPillTone::Neutral,
                    )
                }
                None => ("—".to_owned(), TonalPillTone::Neutral),
            };
            row = row.child(TonalPill::new(text).tone(tone));
        } else {
            row = row.child(Text::body_medium("—"));
        }
        SegmentedRow::new()
            .padding_x(px(16.))
            .padding_y(px(14.))
            .child(row)
    }
}

fn timing(duration: Duration) -> String {
    if duration.as_millis() == 0 {
        "<1 ms".into()
    } else {
        format!("{} ms", duration.as_millis())
    }
}

impl Render for NetworkCheck {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_open) {
            let input = self.input.downgrade();
            window.defer(cx, move |window, cx| {
                if let Some(input) = input.upgrade() {
                    input
                        .read(cx)
                        .presentation()
                        .focus_handle()
                        .focus(window, cx);
                }
            });
        }
        let weak = cx.weak_entity();
        let selector = crate::features::service_check::selector(
            self.service.as_ref(),
            cx,
            move |service, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.state = State::Idle;
                    this.service = service.map(|item| {
                        cx.new(|_| {
                            crate::features::service_check::Check::new(
                                item,
                                this.commands.clone(),
                                None,
                                Duration::from_secs(10),
                            )
                        })
                    });
                    cx.notify();
                });
            },
        );
        let mut body = SheetBody::new().child(selector);
        if let Some(service) = &self.service {
            body = body.child(service.clone());
        } else {
            let weak = cx.weak_entity();
            let running = matches!(self.state, State::Running { .. });
            let action = if running {
                Button::tonal("network-cancel", t!("common.cancel").into_owned()).on_activate(
                    move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.state = State::Idle;
                            cx.notify();
                        });
                    },
                )
            } else {
                Button::filled("network-run", t!("proxies.details.run").into_owned())
                    .disabled(self.input.read(cx).value().trim().is_empty())
                    .on_activate(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| this.start(cx));
                    })
            };
            let field = TextField::filled(
                "network-url",
                t!("settings.maintenance.network_check.address").into_owned(),
                &self.input,
            )
            .shape(gpui_material::theme::CornerShape::uniform(14.0))
            .disabled(running)
            .clearable(!running);
            body = body.child(
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap(px(10.))
                    .child(div().flex_1().min_w_0().child(field))
                    .child(action.size(ControlSize::Small)),
            );
            if let State::Error(message) = &self.state {
                body = body.child(
                    Text::body_medium(message.clone())
                        .color(gpui_material::theme::ColorRole::Error),
                );
            }
            if running {
                body = body.child(Text::body_medium(
                    t!("proxies.details.running").into_owned(),
                ));
            } else {
                body = body.child(
                    SegmentedGroup::new()
                        .row(self.stage(
                            ProbeStage::Dns,
                            &t!("settings.maintenance.network_check.dns"),
                        ))
                        .row(self.stage(ProbeStage::Tcp, "TCP"))
                        .row(self.stage(ProbeStage::Tls, "TLS"))
                        .row(self.stage(ProbeStage::Http, "HTTP")),
                );
            }
        }
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("network-check")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(Scrollbar::vertical("network-scrollbar", &self.scroll))
    }
}
