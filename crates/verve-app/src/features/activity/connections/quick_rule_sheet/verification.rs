//! Verification is owned by the connection sheet and ends when it is dismissed.
use super::super::model::{current_unix_ms, effective_host, format_matched_rule, rule_set_name};
use super::*;
use crate::bridge::UiTelemetryLease;
use rust_i18n::t;
use verve_core::{
    AppSnapshot, QuickRuleChange,
    config::rule_preview::{RuleOrigin, Source},
    kernel::TelemetryKind,
    route_verification::{Verdict, Verification},
};

pub(super) struct Session {
    check: Verification,
    lease: Option<UiTelemetryLease>,
}

impl Session {
    pub(super) fn begin(
        original: ConnectionInfo,
        scope: Option<String>,
        rule: &str,
        resumed: bool,
        store: &UiStore,
    ) -> Option<Self> {
        let snapshot = store.committed_snapshot();
        let saved =
            snapshot.settings.syncable.quick_rules.iter().find(|q| {
                q.enabled && q.profile_id == scope && q.rule.eq_ignore_ascii_case(rule)
            })?;
        let check = Verification::begin(
            original,
            saved.clone(),
            resumed,
            current_unix_ms(),
            &snapshot,
        );
        let lease = (!check.stale()).then(|| store.acquire_telemetry(TelemetryKind::Connections));
        Some(Self { check, lease })
    }

    pub(super) fn observe(&mut self, snapshot: &AppSnapshot) {
        if self.lease.is_some() {
            self.check.observe(snapshot);
            if self.check.stale() || self.check.result().is_some() {
                self.lease = None;
            }
        }
    }

    fn original_live(&self, store: &UiStore) -> bool {
        let old = self.check.original();
        !old.id.is_empty()
            && store
                .activity()
                .connections
                .iter()
                .any(|c| c.id == old.id && c.start_unix_ms == old.start_unix_ms)
    }
}

fn evidence(title: String, conn: &ConnectionInfo, origin: Option<&RuleOrigin>) -> impl IntoElement {
    let label = origin
        .map(|hit| {
            let source = match &hit.source {
                Source::Profile => t!("activity.rules.profile_rule").into_owned(),
                Source::Global => t!("activity.rules.quick_rule_global").into_owned(),
                Source::Fragment(name) => {
                    t!("activity.rules.fragment_rule", name = name.as_str()).into_owned()
                }
                Source::Base => t!("activity.rules.base_yaml").into_owned(),
            };
            format!("#{} · {source}", hit.position)
        })
        .or_else(|| rule_set_name(conn).map(str::to_owned));
    let chain = conn.chains.join(" → ");
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(Text::title_small(title).emphasized(true))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(TonalPill::new(format_matched_rule(conn)).tone(TonalPillTone::Secondary))
                .children(label.map(|s| TonalPill::new(s).tone(TonalPillTone::Tertiary))),
        )
        .child(
            Text::body_medium(if chain.is_empty() {
                "—".to_owned()
            } else {
                chain
            })
            .wrap(),
        )
}

impl QuickRuleSheet {
    /// Current evidence after a successful connection-based submission.
    pub fn verification(&self) -> Option<&Verification> {
        self.verification.as_ref().map(|s| &s.check)
    }

    /// Restore the prior activation state by the saved rule's stable identifier.
    pub fn undo_submission(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.submitting {
            return false;
        }
        let Some(check) = self.verification() else {
            return false;
        };
        let current = self.store.read(cx).committed_snapshot();
        let Some(action) = check.undo(&current.settings.syncable.quick_rules) else {
            return false;
        };
        let id = check.saved().id.clone();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        self.submitting = true;
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .request_change_quick_rule(id, QuickRuleChange::Action(action))
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.submitting = false;
                        match result {
                            Ok(()) => {
                                commands.notify_info(t!("activity.quick_rule.undone").into_owned());
                                this.verification = None;
                                this.shell.close_sheet(window, cx);
                            }
                            Err(e) => {
                                commands.notify_error(crate::i18n::localize_core_error(&e));
                                cx.notify();
                            }
                        }
                    });
                });
            })
            .detach();
        true
    }

    pub(super) fn render_verification(
        &self,
        session: &Session,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let check = &session.check;
        let store = self.store.read(cx);
        let (status, tone) = match check.result().map(|(_, _, v)| v) {
            Some(Verdict::Verified) => (t!("activity.quick_rule.verified"), TonalPillTone::Success),
            Some(Verdict::Different) => {
                (t!("activity.quick_rule.different"), TonalPillTone::Warning)
            }
            Some(Verdict::Unknown) => (
                t!("activity.quick_rule.uncertain"),
                TonalPillTone::Secondary,
            ),
            None if check.stale() => (t!("activity.quick_rule.stale"), TonalPillTone::Warning),
            None => (t!("activity.quick_rule.pending"), TonalPillTone::Primary),
        };
        let weak = cx.weak_entity();
        let disconnect = Button::text(
            "verify-close-old",
            t!("activity.quick_rule.disconnect_old").into_owned(),
        )
        .size(ControlSize::Small)
        .disabled(self.submitting)
        .on_activate(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                if let Some(session) = &this.verification
                    && session.original_live(this.store.read(cx))
                {
                    this.commands
                        .close_connection(Some(session.check.original().id.clone()));
                }
            });
        });
        let old = check.original();
        let tokens = theme_tokens(cx);
        let content = div()
            .id("rule-verification")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(Text::title_medium(effective_host(old).to_owned()).wrap())
                    .child(Text::body_medium(check.saved().rule.clone()).wrap())
                    .child(TonalPill::new(status.into_owned()).tone(tone))
                    .children(check.result().map(|(new, origin, _)| {
                        div()
                            .p(px(14.))
                            .rounded(px(16.))
                            .bg(tokens.surface_container_lowest)
                            .child(evidence(
                                t!("activity.quick_rule.fresh").into_owned(),
                                new,
                                origin,
                            ))
                    }))
                    .child(
                        div()
                            .p(px(14.))
                            .rounded(px(16.))
                            .bg(tokens.surface_container_lowest)
                            .child(evidence(
                                t!("activity.quick_rule.original").into_owned(),
                                old,
                                None,
                            ))
                            .children(
                                (session.original_live(store)
                                    && !check.stale()
                                    && check.result().is_none())
                                .then_some(disconnect),
                            ),
                    ),
            );
        let weak = cx.weak_entity();
        let undo = Button::text("verify-undo", t!("activity.quick_rule.undo").into_owned())
            .disabled(
                self.submitting || check.undo(&store.settings().syncable.quick_rules).is_none(),
            )
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.undo_submission(window, cx));
            });
        let shell = self.shell.clone();
        let done = Button::new("verify-done", t!("activity.quick_rule.done").into_owned())
            .variant(ButtonVariant::Filled)
            .on_activate(move |window, cx| {
                shell.close_sheet(window, cx);
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(content)
                    .child(Scrollbar::vertical("verify-bar", &self.scroll)),
            )
            .child(SheetFooter::new().child(undo).child(done))
    }
}
