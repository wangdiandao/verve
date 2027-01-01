//! A test belongs to one resolved route. Replacing the panel cancels pending work.

use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription, Task,
    Window, div, px,
};
use gpui_material::{Button, ControlSize, Text, TextField, TextFieldEvent, TextFieldState};
use rust_i18n::t;
use std::time::Duration;
use verve_core::{ProbeRoute, ProbeTarget, TargetProbeOutcome as Outcome, TargetProbeReport};
use verve_ui_kit::{SegmentedGroup, format_unix_datetime};

use super::super::model::resolve_delay_test_timeout;
use super::{Kind, chain, row};
use crate::bridge::{CommandDispatcher, UiStore};

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    generation: u64,
    profile: Option<String>,
    groups: Vec<String>,
    node: String,
    route: ProbeRoute,
    timeout: Duration,
}

impl Key {
    pub(super) fn current(store: &UiStore, name: &str) -> Option<Self> {
        let runtime = store.runtime();
        if !runtime.kernel_running || runtime.kernel_transition.is_busy() {
            return None;
        }
        let proxies = store.proxies();
        let group = proxies.groups.iter().find(|g| g.name == name)?;
        let hops = chain::trace(group, proxies);
        if hops.iter().any(|(kind, _)| {
            matches!(
                kind,
                Kind::Cycle | Kind::Missing | Kind::Limit | Kind::Unselected
            )
        }) {
            return None;
        }
        let (index, &(_, node)) = hops
            .iter()
            .enumerate()
            .find(|(_, (kind, _))| *kind == Kind::Node)?;
        Some(Self {
            generation: runtime.kernel_generation,
            profile: runtime.active_profile_id.clone(),
            groups: hops[..index]
                .iter()
                .map(|(_, name)| (*name).to_owned())
                .collect(),
            node: node.to_owned(),
            route: proxies.probe_route(node)?,
            timeout: resolve_delay_test_timeout(
                store.settings().syncable.default_delay_test_timeout_ms,
            ),
        })
    }
}

pub(super) struct Panel {
    pub(super) key: Key,
    commands: CommandDispatcher,
    service: Option<Entity<crate::features::service_check::Check>>,
    input: Entity<TextFieldState>,
    pending: Option<Task<()>>,
    report: Option<TargetProbeReport>,
    error: Option<String>,
    _events: Subscription,
}

impl Panel {
    pub(super) fn new(
        key: Key,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextFieldState::new(window, cx).placeholder("https://"));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Change => {
                    this.error = None;
                    if !this.input.read(cx).value().is_empty() {
                        this.report = None;
                    }
                    cx.notify();
                }
                TextFieldEvent::PressEnter { .. } if this.pending.is_none() => {
                    this.start(window, cx)
                }
                _ => {}
            },
        );
        Self {
            key,
            commands,
            service: None,
            input,
            pending: None,
            report: None,
            error: None,
            _events: events,
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.service.is_some() {
            return;
        }
        let url = self.input.read(cx).value().trim().to_owned();
        if ProbeTarget::parse(&url).is_err() {
            self.error = Some(t!("proxies.details.invalid").into_owned());
            cx.notify();
            return;
        }
        let bus = self.commands.bus().clone();
        let node = self.key.node.clone();
        let timeout = self.key.timeout;
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.report = None;
        self.error = None;
        // Await the reply directly so dropping this task closes the command's receiver.
        self.pending = Some(cx.spawn(async move |this, cx| {
            let result = bus.probe_target(node, url, timeout).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = None;
                match result {
                    Ok(report) => this.report = Some(report),
                    Err(_) => this.error = Some(t!("proxies.delay.error").into_owned()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let selector = crate::features::service_check::selector(
            self.service.as_ref(),
            cx,
            move |service, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.pending = None;
                    this.error = None;
                    this.report = None;
                    this.service = service.map(|item| {
                        cx.new(|_| {
                            crate::features::service_check::Check::new(
                                item,
                                this.commands.clone(),
                                Some(this.key.node.clone()),
                                this.key.timeout,
                            )
                        })
                    });
                    cx.notify();
                });
            },
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .child(selector);
        if let Some(service) = &self.service {
            return body.child(service.clone());
        }
        let weak = cx.weak_entity();
        if self.pending.is_some() {
            return body
                .child(
                    Button::tonal("cancel-target", t!("common.cancel").into_owned()).on_activate(
                        move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.pending = None;
                                cx.notify();
                            });
                        },
                    ),
                )
                .child(Text::body_medium(
                    t!("proxies.details.running").into_owned(),
                ));
        }
        let field = TextField::filled(
            "custom-target",
            t!("proxies.details.custom").into_owned(),
            &self.input,
        )
        .shape(gpui_material::theme::CornerShape::uniform(14.0))
        .clearable(true);
        let run = Button::filled("probe-target", t!("proxies.details.run").into_owned())
            .size(ControlSize::Small)
            .disabled(self.input.read(cx).value().trim().is_empty())
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.start(window, cx));
            });
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().min_w_0().child(field))
                .child(run),
        );
        if let Some(message) = &self.error {
            body = body.child(Text::body_medium(message.clone()));
        }
        if let Some(report) = &self.report {
            let result = match report.outcome {
                Outcome::Measured { delay_ms } => format!("{delay_ms} ms"),
                Outcome::Timeout => t!("proxies.delay.timeout").into_owned(),
                Outcome::Failed => t!("proxies.delay.error").into_owned(),
                Outcome::Busy => t!("proxies.details.busy").into_owned(),
                Outcome::Unavailable => t!("proxies.details.offline").into_owned(),
                Outcome::Stale => t!("proxies.details.changed").into_owned(),
            };
            body = body.child(
                SegmentedGroup::new()
                    .row(
                        row(
                            t!("proxies.details.result"),
                            format!("{} · {result}", report.node),
                        )
                        .id("probe-result"),
                    )
                    .row(row(t!("proxies.details.origin"), report.origin.clone()))
                    .row(row(
                        t!("proxies.details.time"),
                        format_unix_datetime(report.tested_at_unix_secs),
                    )),
            );
        }
        body
    }
}
