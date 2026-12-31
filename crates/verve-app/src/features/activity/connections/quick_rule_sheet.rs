//! Scoped floating `420px` right-hand side sheet for constructing and saving a declarative
//! quick rule directly from an observed [`ConnectionInfo`] with Concept C [`SegmentedGroup`].

use gpui::{
    App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ButtonVariant, ControlSize, Scrollbar, Text};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::kernel::ConnectionInfo;
use verve_ui_kit::{
    EmptyCanvas, MorphLoader, SegmentedGroup, SegmentedRow, SheetBody, SheetFooter, TonalPill,
    TonalPillTone, mono_font_family, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::super::tonal_filter_chip;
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
    let sheet = open_quick_rule_sheet_from_candidates(
        build_quick_rule_candidates(&conn),
        store,
        commands,
        shell,
        window,
        cx,
    );
    sheet.update(cx, |this, _| this.origin = Some(conn));
    sheet
}

/// Opens the scoped [`QuickRuleSheet`] (`420px`) pre-filled with explicit `candidates` in `shell`.
pub(crate) fn open_quick_rule_sheet_from_candidates(
    candidates: Vec<QuickRuleCandidate>,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QuickRuleSheet> {
    let title = rust_i18n::t!("activity.quick_rule.title").into_owned();
    let sheet_shell = shell.clone();
    let sheet =
        cx.new(|cx| QuickRuleSheet::from_candidates(candidates, store, commands, sheet_shell, cx));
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
    origin: Option<ConnectionInfo>,
    verification: Option<verification::Session>,
    scope: Option<String>,
    analysis: crate::features::activity::rule_preview::RulePreview,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
    candidates: Vec<QuickRuleCandidate>,
    selected_candidate: usize,
    selected_policy: String,
    submitting: bool,
    error_message: Option<String>,
    _store_sub: Subscription,
}

mod verification;
impl QuickRuleSheet {
    /// Creates a new [`QuickRuleSheet`] pre-populated with match candidates derived from `conn`.
    pub fn new(
        conn: ConnectionInfo,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut sheet = Self::from_candidates(
            build_quick_rule_candidates(&conn),
            store,
            commands,
            shell,
            cx,
        );
        sheet.origin = Some(conn);
        sheet
    }

    /// Creates a new [`QuickRuleSheet`] pre-populated with explicit `candidates` (for example from
    /// an aggregated process or domain [`verve_core::TrafficBucket`]).
    pub fn from_candidates(
        candidates: Vec<QuickRuleCandidate>,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |this, store, ev: &DomainChanged, cx| {
            if let Some(session) = &mut this.verification
                && matches!(
                    ev.0,
                    DomainKind::Runtime
                        | DomainKind::Activity
                        | DomainKind::Profiles
                        | DomainKind::Settings
                )
            {
                session.observe(&store.read(cx).committed_snapshot());
                cx.notify();
                return;
            }
            if matches!(
                ev.0,
                DomainKind::Proxies | DomainKind::Profiles | DomainKind::Settings
            ) {
                cx.notify();
            }
        });

        Self {
            origin: None,
            verification: None,
            scope: None,
            analysis: Default::default(),
            store,
            commands,
            shell,
            scroll: ScrollHandle::new(),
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

    /// Submits the currently previewed quick rule via [`CommandDispatcher::request_edit_quick_rule`],
    /// retaining the sheet for verification when a source connection is available.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.submitting || self.verification.is_some() {
            return false;
        }
        let Some(rule) = self.preview_rule() else {
            return false;
        };

        if !self
            .analysis
            .check(
                self.store.read(cx),
                self.scope.as_deref(),
                Some(&rule),
                &self.selected_policy,
            )
            .can_add()
        {
            return false;
        }
        self.submitting = true;
        self.error_message = None;
        cx.notify();

        let scope = self.scope.clone();
        let resumed = self
            .store
            .read(cx)
            .settings()
            .syncable
            .quick_rules
            .iter()
            .any(|q| q.profile_id == scope && !q.enabled && q.rule.eq_ignore_ascii_case(&rule));
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .request_edit_quick_rule(
                        scope.clone(),
                        rule.clone(),
                        verve_core::QuickRuleAction::Add,
                    )
                    .await;
                let _ = cx.update(|window, cx| match result {
                    Ok(()) => {
                        commands.notify_info(
                            rust_i18n::t!("activity.quick_rule.added_toast", rule = rule.as_str())
                                .into_owned(),
                        );
                        let _ = weak.update(cx, |this, cx| {
                            this.submitting = false;
                            if let Some(origin) = this.origin.clone() {
                                this.verification = verification::Session::begin(
                                    origin,
                                    scope,
                                    &rule,
                                    resumed,
                                    this.store.read(cx),
                                );
                            }
                            if this.verification.is_some() {
                                this.scroll.set_offset(gpui::point(px(0.), px(0.)));
                                cx.notify();
                            } else {
                                shell.close_sheet(window, cx);
                            }
                        });
                    }
                    Err(err) => {
                        let msg = crate::i18n::localize_core_error(&err);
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
        if let Some(session) = &self.verification {
            return self.render_verification(session, cx).into_any_element();
        }
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let policies = self.policy_options(cx);
        let preview = self.preview_rule();
        let check = self.analysis.check(
            self.store.read(cx),
            self.scope.as_deref(),
            preview.as_deref(),
            &self.selected_policy,
        );

        let weak = cx.weak_entity();
        let findings = check.render(
            self.store.read(cx),
            &policies,
            false,
            move |action, _, cx| {
                use super::super::rule_preview::Resolution;
                let _ = weak.update(cx, |this, cx| match action {
                    Resolution::Page(page) => {
                        this.analysis.page(page);
                        cx.notify();
                    }
                    Resolution::Locate(index) => {
                        this.analysis.locate(index);
                        cx.notify();
                    }
                    Resolution::Adopt(policy) => this.select_policy(policy, cx),
                    Resolution::Disable(_) => {}
                });
            },
        );
        let mut candidates_section = div().flex().flex_col().gap(px(8.0)).child(
            div().px(px(4.0)).child(
                Text::title_small(rust_i18n::t!("activity.quick_rule.match_section").into_owned())
                    .emphasized(true)
                    .color(ColorRole::Primary),
            ),
        );

        if self.candidates.is_empty() {
            candidates_section = candidates_section.child(
                EmptyCanvas::new(
                    rust_i18n::t!("activity.quick_rule.empty_candidates").into_owned(),
                )
                .icon(symbol_icon(Symbol::RULE).size(px(26.0))),
            );
        } else {
            let mut group = SegmentedGroup::new();
            for (idx, candidate) in self.candidates.iter().enumerate() {
                let is_selected = idx == self.selected_candidate;
                let weak = cx.weak_entity();
                group = group.row(
                    SegmentedRow::new()
                        .id(("activity-quick-rule-candidate", idx))
                        .selected(is_selected)
                        .padding_x(px(16.0))
                        .padding_y(px(12.0))
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.select_candidate(idx, cx);
                            });
                        })
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(div().flex().flex_row().child(
                                    TonalPill::new(candidate.kind.clone()).tone(if is_selected {
                                        TonalPillTone::Primary
                                    } else {
                                        TonalPillTone::Secondary
                                    }),
                                ))
                                .child(
                                    div().w_full().min_w_0().child(
                                        Text::body_small(candidate.payload.clone())
                                            .emphasized(true)
                                            .font_family(mono_font.clone())
                                            .truncate_to_container()
                                            .color_override(if is_selected {
                                                tokens.on_primary_container
                                            } else {
                                                tokens.on_surface
                                            }),
                                    ),
                                ),
                        ),
                );
            }
            candidates_section = candidates_section.child(group);
        }

        let mut policy_chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, policy) in policies.iter().enumerate() {
            let is_selected = self.selected_policy == *policy;
            let weak = cx.weak_entity();
            let policy_name = policy.clone();
            policy_chips = policy_chips.child(
                tonal_filter_chip(
                    ("activity-quick-rule-policy", idx),
                    policy.clone(),
                    is_selected,
                    &tokens,
                )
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
                div().px(px(4.0)).child(
                    Text::title_small(
                        rust_i18n::t!("activity.quick_rule.policy_section").into_owned(),
                    )
                    .emphasized(true)
                    .color(ColorRole::Primary),
                ),
            )
            .child(policy_chips);

        let preview_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div().px(px(4.0)).child(
                    Text::title_small(
                        rust_i18n::t!("activity.quick_rule.preview_section").into_owned(),
                    )
                    .emphasized(true)
                    .color(ColorRole::Primary),
                ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(16.0))
                    .py(px(14.0))
                    .rounded(px(18.0))
                    .bg(tokens.surface_container_lowest)
                    .font_family(mono_font)
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface)
                    .child(preview.clone().unwrap_or_else(|| "--".to_owned())),
            );

        let cancel_shell = self.shell.clone();
        let cancel_btn = Button::new(
            "activity-quick-rule-cancel",
            rust_i18n::t!("common.cancel").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Text)
        .on_activate(move |window, cx| {
            cancel_shell.close_sheet(window, cx);
        });

        let weak_submit = cx.weak_entity();
        let submit_btn = Button::new(
            "activity-quick-rule-submit",
            rust_i18n::t!("activity.quick_rule.add_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Filled)
        .leading_icon(if self.submitting {
            MorphLoader::new(
                "activity-quick-rule-submitting",
                rust_i18n::t!("activity.quick_rule.add_btn").into_owned(),
            )
            .size(px(16.0))
            .color(tokens.on_primary)
            .into_any_element()
        } else {
            symbol_icon(Symbol::ADD_CIRCLE).into_any_element()
        })
        .disabled(!check.can_add() || self.submitting)
        .on_activate(move |window, cx| {
            let _ = weak_submit.update(cx, |this, cx| {
                this.submit(window, cx);
            });
        });

        let weak = cx.weak_entity();
        let picker = crate::features::activity::quick_rules_manage_sheet::scope_picker(
            self.store.read(cx),
            self.scope.as_deref(),
            &tokens,
            move |scope, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.submitting {
                        this.scope = scope;
                        this.error_message = None;
                        cx.notify();
                    }
                });
            },
        );
        let body = SheetBody::new()
            .child(picker)
            .child(candidates_section)
            .child(policy_section)
            .child(preview_section)
            .children(findings)
            .when_some(self.error_message.clone(), |el, err| {
                el.child(
                    div()
                        .px(px(14.0))
                        .py(px(12.0))
                        .rounded(px(16.0))
                        .bg(tokens.error_container)
                        .child(
                            Text::body_small(err)
                                .wrap()
                                .color(ColorRole::OnErrorContainer),
                        ),
                )
            });

        div()
            .id("quick-rule-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("quick-rule-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical("quick-rule-scrollbar", &self.scroll)),
            )
            .child(SheetFooter::new().child(cancel_btn).child(submit_btn))
            .into_any_element()
    }
}
