//! Scoped `420px` right-hand side sheet for constructing and saving a declarative quick rule
//! directly from an observed [`ConnectionInfo`].

use gpui::{
    App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
    px,
};
use gpui_material::{Button, ButtonVariant, Chip};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::kernel::ConnectionInfo;
use verve_ui_kit::{EmptyState, SheetBody, SheetFooter, mono_font_family, theme_tokens};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::model::{QuickRuleCandidate, build_quick_rule_candidates};

const QUICK_RULE_SHEET_WIDTH_PX: f32 = 420.0;

/// Opens the scoped [`QuickRuleSheet`] (`420px`) pre-filled from `conn` in `shell`.
pub(crate) fn open_quick_rule_sheet(
    conn: ConnectionInfo,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QuickRuleSheet> {
    let title = rust_i18n::t!("activity.quick_rule.title").into_owned();
    let sheet_shell = shell.clone();
    let sheet = cx.new(|cx| QuickRuleSheet::new(conn, store, commands, sheet_shell, cx));
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into()).width(px(QUICK_RULE_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

/// Scoped `420px` right-hand side sheet for constructing and saving a declarative quick rule
/// directly from an observed [`ConnectionInfo`].
pub struct QuickRuleSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    candidates: Vec<QuickRuleCandidate>,
    selected_candidate: usize,
    selected_policy: String,
    submitting: bool,
    error_message: Option<String>,
    _store_sub: Subscription,
}

impl QuickRuleSheet {
    /// Creates a new [`QuickRuleSheet`] pre-populated with match candidates derived from `conn`.
    pub fn new(
        conn: ConnectionInfo,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let candidates = build_quick_rule_candidates(&conn);
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Proxies | DomainKind::Settings) {
                cx.notify();
            }
        });

        Self {
            store,
            commands,
            shell,
            candidates,
            selected_candidate: 0,
            selected_policy: "DIRECT".to_owned(),
            submitting: false,
            error_message: None,
            _store_sub: store_sub,
        }
    }

    /// Returns the pre-computed quick-rule match candidates.
    pub fn candidates(&self) -> &[QuickRuleCandidate] {
        &self.candidates
    }

    /// Selects the candidate at `index` if in bounds.
    pub fn select_candidate(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.candidates.len() {
            self.selected_candidate = index;
            self.error_message = None;
            cx.notify();
        }
    }

    /// Selects the target policy group (`DIRECT`, `REJECT`, or any proxy group name).
    pub fn select_policy(&mut self, policy: impl Into<String>, cx: &mut Context<Self>) {
        let next = policy.into();
        if !next.trim().is_empty() {
            self.selected_policy = next;
            self.error_message = None;
            cx.notify();
        }
    }

    /// Returns the live formatted Mihomo quick-rule line (e.g. `DOMAIN-SUFFIX,github.com,PROXY`).
    pub fn preview_rule(&self) -> Option<String> {
        self.candidates
            .get(self.selected_candidate)
            .map(|c| c.format_rule(&self.selected_policy))
    }

    /// Returns all available policy choices (`DIRECT`, `REJECT`, plus groups from [`UiStore`]).
    pub fn policy_options(&self, cx: &App) -> Vec<String> {
        let mut options = vec!["DIRECT".to_owned(), "REJECT".to_owned()];
        for group in &self.store.read(cx).proxies().groups {
            if !options.iter().any(|existing| existing == &group.name) {
                options.push(group.name.clone());
            }
        }
        options
    }

    /// Submits the currently previewed quick rule via [`CommandDispatcher::request_add_quick_rule`],
    /// showing a toast and closing the side sheet upon completion.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.submitting {
            return false;
        }
        let Some(rule) = self.preview_rule() else {
            return false;
        };

        self.submitting = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_add_quick_rule(rule.clone()).await;
                let _ = cx.update(|window, cx| match result {
                    Ok(()) => {
                        commands.notify_info(
                            rust_i18n::t!("activity.quick_rule.added_toast", rule = rule.as_str())
                                .into_owned(),
                        );
                        shell.close_sheet(window, cx);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        commands.notify_error(msg.clone());
                        let _ = weak.update(cx, |this, cx| {
                            this.submitting = false;
                            this.error_message = Some(msg);
                            cx.notify();
                        });
                    }
                });
            })
            .detach();

        true
    }
}

impl Render for QuickRuleSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let policies = self.policy_options(cx);
        let preview = self.preview_rule();

        let mut candidates_section = div().flex().flex_col().gap(px(8.0)).child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tokens.primary)
                .child(rust_i18n::t!("activity.quick_rule.match_section").into_owned()),
        );

        if self.candidates.is_empty() {
            candidates_section = candidates_section.child(
                EmptyState::new(
                    rust_i18n::t!("activity.quick_rule.empty_candidates").into_owned(),
                    "",
                )
                .borderless(),
            );
        } else {
            for (idx, candidate) in self.candidates.iter().enumerate() {
                let is_selected = idx == self.selected_candidate;
                let weak = cx.weak_entity();
                candidates_section = candidates_section.child(
                    div()
                        .id(("activity-quick-rule-candidate", idx))
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(if is_selected {
                            tokens.primary_container
                        } else {
                            tokens.surface_container_low
                        })
                        .border_1()
                        .border_color(if is_selected {
                            tokens.primary
                        } else {
                            tokens.outline_variant
                        })
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.select_candidate(idx, cx);
                            });
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_selected {
                                    tokens.on_primary_container
                                } else {
                                    tokens.primary
                                })
                                .child(candidate.kind.clone()),
                        )
                        .child(
                            div()
                                .font_family(mono_font.clone())
                                .text_xs()
                                .text_color(if is_selected {
                                    tokens.on_primary_container
                                } else {
                                    tokens.on_surface
                                })
                                .child(candidate.payload.clone()),
                        ),
                );
            }
        }

        let mut policy_chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, policy) in policies.iter().enumerate() {
            let is_selected = self.selected_policy == *policy;
            let weak = cx.weak_entity();
            let policy_name = policy.clone();
            policy_chips = policy_chips.child(
                Chip::filter(("activity-quick-rule-policy", idx), policy.clone())
                    .selected(is_selected)
                    .on_change(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.select_policy(policy_name.clone(), cx);
                        });
                    }),
            );
        }

        let policy_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.primary)
                    .child(rust_i18n::t!("activity.quick_rule.policy_section").into_owned()),
            )
            .child(policy_chips);

        let preview_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.primary)
                    .child(rust_i18n::t!("activity.quick_rule.preview_section").into_owned()),
            )
            .child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(tokens.surface_container)
                    .border_1()
                    .border_color(tokens.outline_variant)
                    .font_family(mono_font)
                    .text_xs()
                    .text_color(tokens.on_surface)
                    .child(preview.clone().unwrap_or_else(|| "--".to_owned())),
            );

        let cancel_shell = self.shell.clone();
        let cancel_btn = Button::new(
            "activity-quick-rule-cancel",
            rust_i18n::t!("common.cancel").into_owned(),
        )
        .variant(ButtonVariant::Outlined)
        .on_activate(move |window, cx| {
            cancel_shell.close_sheet(window, cx);
        });

        let weak_submit = cx.weak_entity();
        let submit_btn = Button::new(
            "activity-quick-rule-submit",
            rust_i18n::t!("activity.quick_rule.add_btn").into_owned(),
        )
        .variant(ButtonVariant::Filled)
        .leading_icon(symbol_icon(Symbol::ADD_CIRCLE))
        .disabled(preview.is_none() || self.submitting)
        .on_activate(move |window, cx| {
            let _ = weak_submit.update(cx, |this, cx| {
                this.submit(window, cx);
            });
        });

        div()
            .id("quick-rule-sheet")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(
                SheetBody::new()
                    .child(candidates_section)
                    .child(policy_section)
                    .child(preview_section)
                    .when_some(self.error_message.clone(), |el, err| {
                        el.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(10.0))
                                .bg(tokens.error_container)
                                .text_xs()
                                .text_color(tokens.on_error_container)
                                .child(err),
                        )
                    }),
            )
            .child(SheetFooter::new().child(cancel_btn).child(submit_btn))
    }
}
