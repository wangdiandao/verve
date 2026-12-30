//! Scope, priority and activation controls for saved quick rules.

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, CornerShape, LogicalEdges};
use gpui_material::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Scrollbar, SemanticTone,
    Text, TextField, TextFieldColorOverrides, TextFieldColors, TextFieldEvent, TextFieldState,
    Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::{DomainKind, QuickRuleChange};
use verve_ui_kit::{
    MorphLoader, SegmentedGroup, SegmentedRow, SheetBody, ThemeTokens, mono_font_family,
    theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::connections::rule_type_needs_no_resolve;
use super::tonal_filter_chip;

pub(super) fn scope_picker(
    store: &UiStore,
    scope: Option<&str>,
    tokens: &ThemeTokens,
    select: impl Fn(Option<String>, &mut App) + 'static,
) -> impl IntoElement {
    let profiles = store.profiles();
    let target = scope.or(profiles.active_profile_id.as_deref());
    let profile = profiles
        .profiles
        .iter()
        .find(|p| Some(p.id.as_str()) == target);
    let select = std::rc::Rc::new(select);
    let global = select.clone();
    div()
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .when_some(profile, |row, profile| {
            let id = profile.id.clone();
            row.child(
                tonal_filter_chip(
                    "quick-rule-global",
                    rust_i18n::t!("activity.rules.quick_rule_global").into_owned(),
                    scope.is_none(),
                    tokens,
                )
                .on_change(move |_, _, cx| global(None, cx)),
            )
            .child(
                tonal_filter_chip(
                    "quick-rule-profile",
                    profile.name.clone(),
                    scope.is_some(),
                    tokens,
                )
                .on_change(move |_, _, cx| select(Some(id.clone()), cx)),
            )
        })
}

const QUICK_RULES_MANAGE_SHEET_WIDTH_PX: f32 = 460.0;

/// Supported rule types in the manual quick-rule composer.
///
/// `MATCH` / `FINAL` are intentionally excluded because quick rules are prepended at index 0
/// before all profile rules; a catch-all rule at the top would shadow every subsequent rule.
pub const MANUAL_QUICK_RULE_TYPES: &[&str] = &[
    "DOMAIN-SUFFIX",
    "DOMAIN",
    "DOMAIN-KEYWORD",
    "IP-CIDR",
    "IP-CIDR6",
    "PROCESS-NAME",
    "PROCESS-PATH",
    "GEOIP",
    "GEOSITE",
    "RULE-SET",
    "AND",
    "OR",
    "NOT",
];

/// Validates and formats `(rule_type, payload, policy)` into a canonical Mihomo rule line.
///
/// - Rejects catch-all types (`MATCH`, `FINAL`) that would shadow all subsequent rules.
/// - Automatically appends `,no-resolve` for `IP-CIDR`, `IP-CIDR6`, and `GEOIP` rules (and
///   accepts an optional trailing `,no-resolve` suffix in `payload` without rejecting it).
/// - Allows commas inside `PROCESS-PATH` payloads for Windows directories containing commas.
pub fn format_manual_quick_rule(
    rule_type: &str,
    payload: &str,
    policy: &str,
) -> Result<String, String> {
    let kind = rule_type.trim().to_ascii_uppercase();
    if kind.is_empty()
        || kind.contains([',', '\r', '\n'])
        || matches!(kind.as_str(), "MATCH" | "FINAL")
    {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_type").into_owned());
    }
    let policy = policy.trim();
    if policy.is_empty() || policy.contains([',', '\r', '\n']) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_policy").into_owned());
    }
    let raw_payload = payload.trim();
    if raw_payload.is_empty() || raw_payload.contains(['\r', '\n']) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_payload").into_owned());
    }

    if matches!(kind.as_str(), "AND" | "OR" | "NOT") {
        let line = format!("{kind},{raw_payload},{policy}");
        return verve_core::config::rule_preview::supports_logical_rule(&line)
            .then_some(line)
            .ok_or_else(|| rust_i18n::t!("activity.rules.invalid_expression").into_owned());
    }

    // Strip an optional trailing `,no-resolve` option from payload cleanly so users typing
    // `1.1.1.1/32,no-resolve` or `CN,no-resolve` are accepted instead of rejected.
    let (clean_payload, explicit_no_resolve) = if let Some((head, tail)) =
        raw_payload.rsplit_once(',')
        && tail.trim().eq_ignore_ascii_case("no-resolve")
    {
        (head.trim(), true)
    } else {
        (raw_payload, false)
    };

    let allow_comma = kind == "PROCESS-PATH";
    if clean_payload.is_empty() || (!allow_comma && clean_payload.contains(',')) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_payload").into_owned());
    }

    let append_no_resolve = rule_type_needs_no_resolve(&kind) || explicit_no_resolve;
    if append_no_resolve {
        Ok(format!("{kind},{clean_payload},{policy},no-resolve"))
    } else {
        Ok(format!("{kind},{clean_payload},{policy}"))
    }
}

/// Opens the scoped [`QuickRulesManageSheet`] (`460px`) in `shell`.
pub(crate) fn open_quick_rules_manage_sheet(
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: &ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QuickRulesManageSheet> {
    let title = rust_i18n::t!("activity.rules.quick_rules_title").into_owned();
    let sheet = cx.new(|cx| QuickRulesManageSheet::new(store, commands, cx));
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into())
            .width(px(QUICK_RULES_MANAGE_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

mod note;
use note::NoteDraft;

/// Scoped `460px` right-hand side sheet listing saved `SettingsSlice::syncable.quick_rules`,
/// supporting deletion via `remove_quick_rule` and manual rule creation via `request_add_quick_rule`.
pub struct QuickRulesManageSheet {
    scope: Option<String>,
    analysis: crate::features::activity::rule_preview::RulePreview,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    scroll: ScrollHandle,
    selected_rule_type: String,
    payload_state: Option<Entity<TextFieldState>>,
    _payload_sub: Option<Subscription>,
    payload: String,
    selected_policy: String,
    composer_open: bool,
    adding: bool,
    editing_rule: Option<String>,
    note: Option<NoteDraft>,
    error_message: Option<String>,
    _store_sub: Subscription,
}

impl QuickRulesManageSheet {
    /// Creates a new [`QuickRulesManageSheet`] subscribed to `Settings` and `Proxies`.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |this, store, ev: &DomainChanged, cx| {
            if ev.0 == DomainKind::Settings
                && let Some(note) = &this.note
                && !store
                    .read(cx)
                    .settings()
                    .syncable
                    .quick_rules
                    .iter()
                    .any(|entry| entry.id == note.id)
            {
                this.note = None;
            }
            if matches!(
                ev.0,
                DomainKind::Settings | DomainKind::Profiles | DomainKind::Proxies
            ) {
                cx.notify();
            }
        });

        Self {
            scope: None,
            analysis: Default::default(),
            store,
            commands,
            scroll: ScrollHandle::new(),
            selected_rule_type: "DOMAIN-SUFFIX".to_owned(),
            payload_state: None,
            _payload_sub: None,
            payload: String::new(),
            selected_policy: "DIRECT".to_owned(),
            composer_open: false,
            adding: false,
            editing_rule: None,
            note: None,
            error_message: None,
            _store_sub: store_sub,
        }
    }

    fn entries<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = &'a verve_core::config::QuickRule> {
        self.store
            .read(cx)
            .settings()
            .syncable
            .quick_rules
            .iter()
            .filter(|entry| entry.profile_id == self.scope)
    }

    /// Returns rules in the selected scope, including paused entries.
    pub fn saved_rules(&self, cx: &App) -> Vec<String> {
        self.entries(cx).map(|entry| entry.rule.clone()).collect()
    }

    /// Returns the currently selected manual rule type (e.g. `DOMAIN-SUFFIX`).
    pub fn rule_type(&self) -> &str {
        &self.selected_rule_type
    }

    /// Selects the rule type for the manual rule composer.
    pub fn select_rule_type(&mut self, rule_type: impl Into<String>, cx: &mut Context<Self>) {
        let next = rule_type.into().trim().to_ascii_uppercase();
        if !next.is_empty() && self.selected_rule_type != next {
            self.selected_rule_type = next;
            self.error_message = None;
            cx.notify();
        }
    }

    /// Returns the current manual payload input text.
    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// Updates the manual payload text and synchronizes the retained [`TextFieldState`].
    pub fn set_payload(
        &mut self,
        payload: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = payload.into();
        self.payload = next.clone();
        self.error_message = None;
        let state = self.ensure_payload_state(window, cx);
        state.update(cx, |editor, cx| {
            editor.set_value(next, window, cx);
        });
        cx.notify();
    }

    /// Returns the currently selected target policy for the manual rule composer.
    pub fn selected_policy(&self) -> &str {
        &self.selected_policy
    }

    /// Selects the target policy (`DIRECT`, `REJECT`, or any proxy group name).
    pub fn select_policy(&mut self, policy: impl Into<String>, cx: &mut Context<Self>) {
        let next = policy.into();
        if !next.trim().is_empty() {
            self.selected_policy = next;
            self.error_message = None;
            cx.notify();
        }
    }

    /// Returns all available policy choices (`DIRECT`, `REJECT`, plus groups from `ProxiesSlice`).
    pub fn policy_options(&self, cx: &App) -> Vec<String> {
        let mut options = vec!["DIRECT".to_owned(), "REJECT".to_owned()];
        for group in &self.store.read(cx).proxies().groups {
            if !options.iter().any(|existing| existing == &group.name) {
                options.push(group.name.clone());
            }
        }
        options
    }

    /// Returns the formatted preview rule or a validation error message.
    pub fn preview_rule(&self) -> Result<String, String> {
        format_manual_quick_rule(
            &self.selected_rule_type,
            &self.payload,
            &self.selected_policy,
        )
    }

    /// Returns `true` when an add or remove mutation is currently in flight.
    pub fn is_busy(&self) -> bool {
        self.adding || self.editing_rule.is_some()
    }

    /// Submits the manually composed quick rule via [`CommandDispatcher::request_edit_quick_rule`].
    pub fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.is_busy() {
            return false;
        }
        let rule = match self.preview_rule() {
            Ok(rule) => rule,
            Err(err) => {
                self.error_message = Some(err);
                cx.notify();
                return false;
            }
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
        self.adding = true;
        self.error_message = None;
        cx.notify();

        let scope = self.scope.clone();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .request_edit_quick_rule(scope, rule.clone(), verve_core::QuickRuleAction::Add)
                    .await;
                let _ = cx.update(|window, cx| match result {
                    Ok(()) => {
                        commands.notify_info(
                            rust_i18n::t!("activity.quick_rule.added_toast", rule = rule.as_str())
                                .into_owned(),
                        );
                        let _ = weak.update(cx, |this, cx| {
                            this.adding = false;
                            this.payload.clear();
                            this.composer_open = false;
                            if let Some(state) = &this.payload_state {
                                state.update(cx, |editor, cx| {
                                    editor.set_value(String::new(), window, cx);
                                });
                            }
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        let msg = crate::i18n::localize_core_error(&err);
                        commands.notify_error(msg.clone());
                        let _ = weak.update(cx, |this, cx| {
                            this.adding = false;
                            this.error_message = Some(msg);
                            cx.notify();
                        });
                    }
                });
            })
            .detach();

        true
    }

    /// Removes `rule` via [`CommandDispatcher::request_edit_quick_rule`] with a busy guard
    /// and emits a snackbar notification upon completion.
    pub fn remove_rule(
        &mut self,
        rule: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.edit_rule(rule.into(), verve_core::QuickRuleAction::Remove, window, cx)
    }

    /// Apply a row action to the selected scope while serializing submissions.
    pub fn edit_rule(
        &mut self,
        rule: String,
        action: verve_core::QuickRuleAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self
            .entries(cx)
            .find(|entry| entry.rule == rule)
            .map(|entry| entry.id.clone())
        else {
            return false;
        };
        self.change_entry(id, QuickRuleChange::Action(action), window, cx)
    }

    fn change_entry(
        &mut self,
        id: String,
        change: QuickRuleChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_busy() {
            return false;
        }
        let Some(rule) = self
            .store
            .read(cx)
            .settings()
            .syncable
            .quick_rules
            .iter()
            .find(|entry| {
                entry.id == id
                    && (entry.profile_id == self.scope
                        || matches!(
                            change,
                            QuickRuleChange::Action(verve_core::QuickRuleAction::SetEnabled(false))
                        ))
            })
            .map(|entry| entry.rule.clone())
        else {
            return false;
        };
        let saving_note = matches!(change, QuickRuleChange::Note(_));
        let removing = matches!(
            change,
            QuickRuleChange::Action(verve_core::QuickRuleAction::Remove)
        );
        self.editing_rule = Some(id.clone());
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_change_quick_rule(id, change).await;
                let _ = cx.update(|_, cx| match result {
                    Ok(()) => {
                        if removing {
                            commands.notify_info(
                                rust_i18n::t!(
                                    "activity.rules.quick_rules_removed_toast",
                                    rule = rule.as_str()
                                )
                                .into_owned(),
                            );
                        }
                        let _ = weak.update(cx, |this, cx| {
                            this.editing_rule = None;
                            if saving_note {
                                this.note = None;
                            }
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        let msg = crate::i18n::localize_core_error(&err);
                        commands.notify_error(msg.clone());
                        let _ = weak.update(cx, |this, cx| {
                            this.editing_rule = None;
                            this.error_message = Some(msg);
                            cx.notify();
                        });
                    }
                });
            })
            .detach();

        true
    }

    fn ensure_payload_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextFieldState> {
        let desired_placeholder = match self.selected_rule_type.as_str() {
            "AND" | "OR" => "((DOMAIN,example.org),(NETWORK,TCP))".to_owned(),
            "NOT" => "((DOMAIN,example.org))".to_owned(),
            "RULE-SET" => rust_i18n::t!("activity.rules.provider_name").into_owned(),
            _ => rust_i18n::t!("activity.rules.quick_rules_payload_placeholder").into_owned(),
        };
        if let Some(state) = &self.payload_state {
            if state.read(cx).presentation().placeholder().as_ref() != desired_placeholder.as_str()
            {
                state.update(cx, |editor, cx| {
                    editor.set_placeholder(desired_placeholder, window, cx);
                });
            }
            return state.clone();
        }

        let initial_payload = self.payload.clone();
        let state = cx.new(|cx| {
            let mut editor = TextFieldState::new(window, cx).placeholder(desired_placeholder);
            if !initial_payload.is_empty() {
                editor.set_value(initial_payload, window, cx);
            }
            editor
        });
        let sub = cx.subscribe(&state, |this, state, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Change) {
                let next = state.read(cx).value().to_string();
                if this.payload != next {
                    this.payload = next;
                    this.error_message = None;
                    cx.notify();
                }
            }
        });
        self.payload_state = Some(state.clone());
        self._payload_sub = Some(sub);
        state
    }

    fn render_saved_rule_row(
        &self,
        idx: usize,
        entry: &verve_core::config::QuickRule,
        last: bool,
        tokens: &ThemeTokens,
        mono_font: &SharedString,
        cx: &Context<Self>,
    ) -> SegmentedRow {
        use verve_core::QuickRuleAction::*;
        let rule = entry.rule.as_str();
        let editing = self.note.as_ref().filter(|draft| draft.id == entry.id);
        let mut trailing = div()
            .flex()
            .flex_none()
            .items_center()
            .child(self.note_button(entry, cx));
        let (icon, label) = if entry.enabled {
            (
                Symbol::PAUSE,
                rust_i18n::t!("activity.rules.quick_rule_disable"),
            )
        } else {
            (
                Symbol::PLAY_ARROW,
                rust_i18n::t!("activity.rules.quick_rule_enable"),
            )
        };
        for (key, action, icon, label, disabled) in [
            (
                "up",
                MoveUp,
                Symbol::ARROW_UPWARD,
                rust_i18n::t!("activity.rules.quick_rule_up"),
                idx == 0,
            ),
            (
                "down",
                MoveDown,
                Symbol::ARROW_DOWNWARD,
                rust_i18n::t!("activity.rules.quick_rule_down"),
                last,
            ),
            ("toggle", SetEnabled(!entry.enabled), icon, label, false),
            (
                "delete",
                Remove,
                Symbol::DELETE,
                rust_i18n::t!("activity.rules.quick_rules_delete_tooltip", rule = rule),
                false,
            ),
        ] {
            let id = format!("quick-rule-{key}-{}", entry.id);
            let label = label.into_owned();
            let weak = cx.weak_entity();
            let rule_id = entry.id.clone();
            let button = IconButton::new(
                SharedString::from(id.clone()),
                if action == Remove {
                    label.clone()
                } else {
                    format!("{label} {rule}")
                },
                symbol_icon(icon),
            )
            .size(ControlSize::ExtraSmall)
            .variant(IconButtonVariant::Standard)
            .when(action == Remove, |b| b.tone(SemanticTone::Danger))
            .disabled(self.is_busy() || disabled)
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.change_entry(rule_id.clone(), QuickRuleChange::Action(action), window, cx);
                });
            });
            trailing = trailing.child(Tooltip::plain(
                SharedString::from(format!("{id}-tip")),
                button,
                label,
            ));
        }
        SegmentedRow::new()
            .id(SharedString::from(format!("quick-rule-saved-{}", entry.id)))
            .padding_x(px(16.0))
            .padding_y(px(10.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        Text::body_medium(rule.to_owned())
                            .emphasized(entry.enabled)
                            .font_family(mono_font.clone())
                            .wrap()
                            .color_override(if entry.enabled {
                                tokens.on_surface
                            } else {
                                tokens.on_surface_variant
                            }),
                    )
                    .when(editing.is_none() && !entry.note.is_empty(), |row| {
                        row.child(Text::body_medium(entry.note.clone()).wrap())
                    })
                    .child(if let Some(draft) = editing {
                        self.note_controls(draft, cx).into_any_element()
                    } else {
                        div()
                            .w_full()
                            .flex()
                            .justify_end()
                            .child(trailing)
                            .into_any_element()
                    }),
            )
    }
}

impl Render for QuickRulesManageSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let payload_state = self.ensure_payload_state(window, cx);
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let policies = self.policy_options(cx);
        let preview = self.preview_rule();
        let editable = !self.is_busy();
        let check = self.analysis.check(
            self.store.read(cx),
            self.scope.as_deref(),
            preview.as_deref().ok(),
            &self.selected_policy,
        );
        let can_add = check.can_add();
        let weak = cx.weak_entity();
        let findings = check.render(
            self.store.read(cx),
            &policies,
            editable,
            move |action, window, cx| {
                use super::rule_preview::Resolution;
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
                    Resolution::Disable(id) => {
                        this.change_entry(
                            id,
                            QuickRuleChange::Action(verve_core::QuickRuleAction::SetEnabled(false)),
                            window,
                            cx,
                        );
                    }
                });
            },
        );
        let saved_rules: Vec<_> = self.entries(cx).collect();
        let is_busy = self.is_busy();

        let mut type_chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, &rule_type) in MANUAL_QUICK_RULE_TYPES.iter().enumerate() {
            let is_selected = self.selected_rule_type == rule_type;
            let weak = cx.weak_entity();
            type_chips = type_chips.child(
                tonal_filter_chip(
                    ("quick-rules-manage-type", idx),
                    rule_type,
                    is_selected,
                    &tokens,
                )
                .on_change(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.select_rule_type(rule_type, cx);
                    });
                }),
            );
        }

        let mut policy_chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, policy) in policies.iter().enumerate() {
            let is_selected = self.selected_policy == *policy;
            let weak = cx.weak_entity();
            let policy_name = policy.clone();
            policy_chips = policy_chips.child(
                tonal_filter_chip(
                    ("quick-rules-manage-policy", idx),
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

        let weak_add = cx.weak_entity();
        let add_btn = Button::new(
            "quick-rules-manage-add",
            rust_i18n::t!("activity.quick_rule.add_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Filled)
        .leading_icon(if self.adding {
            MorphLoader::new(
                "quick-rules-manage-adding",
                rust_i18n::t!("activity.quick_rule.add_btn").into_owned(),
            )
            .size(px(16.0))
            .color(tokens.on_primary)
            .into_any_element()
        } else {
            symbol_icon(Symbol::ADD_CIRCLE).into_any_element()
        })
        .disabled(!can_add || is_busy)
        .on_activate(move |window, cx| {
            let _ = weak_add.update(cx, |this, cx| {
                this.add_rule(window, cx);
            });
        });

        let preview_text = match &preview {
            Ok(rule) => rule.clone(),
            Err(_) => {
                let placeholder = if self.payload.trim().is_empty() {
                    "..."
                } else {
                    self.payload.trim()
                };
                if rule_type_needs_no_resolve(&self.selected_rule_type) {
                    format!(
                        "{},{},{},no-resolve",
                        self.selected_rule_type, placeholder, self.selected_policy
                    )
                } else {
                    format!(
                        "{},{},{}",
                        self.selected_rule_type, placeholder, self.selected_policy
                    )
                }
            }
        };

        let payload_colors = TextFieldColors {
            unfocused: TextFieldColorOverrides {
                container: Some(tokens.surface_container_lowest),
                ..Default::default()
            },
            focused: TextFieldColorOverrides {
                container: Some(tokens.surface_container_lowest),
                ..Default::default()
            },
            ..Default::default()
        };

        let mut composer_group = SegmentedGroup::new().row(
            SegmentedRow::new()
                .padding_x(px(16.0))
                .padding_y(px(14.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            Text::label_medium(
                                rust_i18n::t!("activity.rules.quick_rules_type_label").into_owned(),
                            )
                            .emphasized(true)
                            .color(ColorRole::OnSurfaceVariant),
                        )
                        .child(type_chips),
                ),
        );

        composer_group = composer_group.row(
            SegmentedRow::new()
                .padding_x(px(16.0))
                .padding_y(px(14.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            Text::label_medium(
                                rust_i18n::t!("activity.rules.quick_rules_payload_label")
                                    .into_owned(),
                            )
                            .emphasized(true)
                            .color(ColorRole::OnSurfaceVariant),
                        )
                        .child(
                            TextField::filled(
                                "quick-rules-manage-payload",
                                rust_i18n::t!("activity.rules.quick_rules_payload_label")
                                    .into_owned(),
                                &payload_state,
                            )
                            .show_label(false)
                            .shape(CornerShape::Radii([14.0; 4]))
                            .indicator_width(px(0.0), px(0.0))
                            .colors(payload_colors)
                            .content_padding(LogicalEdges::new(8.0, 12.0, 8.0, 12.0))
                            .clearable(true)
                            .min_height(px(38.0)),
                        ),
                ),
        );

        composer_group = composer_group
            .row(
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                Text::label_medium(
                                    rust_i18n::t!("activity.quick_rule.policy_section")
                                        .into_owned(),
                                )
                                .emphasized(true)
                                .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(policy_chips),
                    ),
            )
            .row(
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w_full()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(12.0))
                                    .bg(tokens.surface_container_lowest)
                                    .child(
                                        Text::body_medium(preview_text)
                                            .emphasized(true)
                                            .font_family(mono_font.clone())
                                            .wrap()
                                            .color_override(if preview.is_ok() {
                                                tokens.on_surface
                                            } else {
                                                tokens.on_surface_variant
                                            }),
                                    ),
                            )
                            .children(findings)
                            .child(div().flex().justify_end().child(add_btn)),
                    ),
            );

        let composer_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(composer_group)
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

        let weak = cx.weak_entity();
        let toggle = Button::tonal(
            "quick-rule-compose",
            if self.composer_open {
                rust_i18n::t!("activity.rules.quick_rules_collapse").into_owned()
            } else {
                rust_i18n::t!("activity.rules.quick_rules_add_section").into_owned()
            },
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(if self.composer_open {
            Symbol::CLOSE
        } else {
            Symbol::ADD_CIRCLE
        }))
        .disabled(is_busy)
        .on_activate(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.composer_open = !this.composer_open;
                cx.notify();
            });
        });
        let saved_header = div()
            .w_full()
            .px(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                Text::title_small(
                    rust_i18n::t!(
                        "activity.rules.quick_rules_saved_count",
                        count = saved_rules.len()
                    )
                    .into_owned(),
                )
                .emphasized(true)
                .color(ColorRole::OnSurface),
            )
            .child(toggle);

        let weak = cx.weak_entity();
        let picker = scope_picker(
            self.store.read(cx),
            self.scope.as_deref(),
            &tokens,
            move |scope, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.is_busy() {
                        if this.scope != scope {
                            this.note = None;
                        }
                        this.scope = scope;
                        this.error_message = None;
                        cx.notify();
                    }
                });
            },
        );
        let mut body = SheetBody::new().child(picker);
        if !saved_rules.is_empty() {
            body = body.child(saved_header);
        }
        if saved_rules.is_empty() || self.composer_open {
            body = body.child(composer_section);
        }
        if !saved_rules.is_empty() {
            let mut saved_group = SegmentedGroup::new();
            for (idx, rule) in saved_rules.iter().enumerate() {
                saved_group = saved_group.row(self.render_saved_rule_row(
                    idx,
                    rule,
                    idx + 1 == saved_rules.len(),
                    &tokens,
                    &mono_font,
                    cx,
                ));
            }
            body = body.child(saved_group);
        }

        div()
            .id("quick-rules-manage-sheet")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("quick-rules-manage-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical(
                        "quick-rules-manage-scrollbar",
                        &self.scroll,
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_manual_quick_rule_handles_standard_no_resolve_process_path_and_rejects_match() {
        assert_eq!(
            format_manual_quick_rule("domain-suffix", "github.com", "Proxy").unwrap(),
            "DOMAIN-SUFFIX,github.com,Proxy"
        );
        assert_eq!(
            format_manual_quick_rule("IP-CIDR", "1.1.1.1/32", "DIRECT").unwrap(),
            "IP-CIDR,1.1.1.1/32,DIRECT,no-resolve"
        );
        assert_eq!(
            format_manual_quick_rule("IP-CIDR6", "2606:4700:4700::1111/128,no-resolve", "DIRECT")
                .unwrap(),
            "IP-CIDR6,2606:4700:4700::1111/128,DIRECT,no-resolve"
        );
        assert_eq!(
            format_manual_quick_rule("GEOIP", "CN", "DIRECT").unwrap(),
            "GEOIP,CN,DIRECT,no-resolve"
        );
        assert_eq!(
            format_manual_quick_rule("PROCESS-PATH", r"C:\Users\Doe, John\app.exe", "Proxy")
                .unwrap(),
            r"PROCESS-PATH,C:\Users\Doe, John\app.exe,Proxy"
        );
        assert_eq!(
            format_manual_quick_rule("AND", "((DOMAIN,x),(NETWORK,TCP))", "DIRECT").unwrap(),
            "AND,((DOMAIN,x),(NETWORK,TCP)),DIRECT"
        );
        assert!(format_manual_quick_rule("NOT", "((DOMAIN,x),(NETWORK,TCP))", "DIRECT").is_err());
        assert!(!MANUAL_QUICK_RULE_TYPES.contains(&"MATCH"));
        assert!(MANUAL_QUICK_RULE_TYPES.contains(&"PROCESS-PATH"));
        assert!(format_manual_quick_rule("MATCH", "ignored", "DIRECT").is_err());
        assert!(format_manual_quick_rule("FINAL", "ignored", "DIRECT").is_err());
        assert!(format_manual_quick_rule("DOMAIN", "   ", "DIRECT").is_err());
        assert!(format_manual_quick_rule("DOMAIN", "a,b", "DIRECT").is_err());
        assert!(format_manual_quick_rule("DOMAIN", "example.com", "  ").is_err());
    }
}
