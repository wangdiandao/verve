//! Scoped `460px` right-hand side sheet for viewing, manually adding, and deleting saved
//! declarative quick rules (`SettingsSlice::syncable.quick_rules`).

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder,
    px,
};
use gpui_material::{
    Button, ButtonVariant, Chip, ControlSize, IconButton, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_ui_kit::{EmptyState, SheetBody, ThemeTokens, mono_font_family, theme_tokens};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

const QUICK_RULES_MANAGE_SHEET_WIDTH_PX: f32 = 460.0;

/// Supported rule types in the manual quick-rule composer.
pub const MANUAL_QUICK_RULE_TYPES: &[&str] = &[
    "DOMAIN-SUFFIX",
    "DOMAIN",
    "DOMAIN-KEYWORD",
    "IP-CIDR",
    "IP-CIDR6",
    "PROCESS-NAME",
    "GEOIP",
    "GEOSITE",
    "MATCH",
];

/// Validates and formats `(rule_type, payload, policy)` into a canonical Mihomo rule line.
///
/// For `MATCH`, `payload` is ignored and `MATCH,<policy>` is produced. For all other rule types,
/// a non-empty single-line `payload` without commas is required.
pub fn format_manual_quick_rule(
    rule_type: &str,
    payload: &str,
    policy: &str,
) -> Result<String, String> {
    let kind = rule_type.trim().to_ascii_uppercase();
    if kind.is_empty() || kind.contains([',', '\r', '\n']) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_type").into_owned());
    }
    let policy = policy.trim();
    if policy.is_empty() || policy.contains([',', '\r', '\n']) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_policy").into_owned());
    }
    if kind == "MATCH" {
        return Ok(format!("MATCH,{policy}"));
    }
    let payload = payload.trim();
    if payload.is_empty() || payload.contains([',', '\r', '\n']) {
        return Err(rust_i18n::t!("activity.rules.quick_rules_error_payload").into_owned());
    }
    Ok(format!("{kind},{payload},{policy}"))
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

/// Scoped `460px` right-hand side sheet listing saved `SettingsSlice::syncable.quick_rules`,
/// supporting deletion via `remove_quick_rule` and manual rule creation via `request_add_quick_rule`.
pub struct QuickRulesManageSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    selected_rule_type: String,
    payload_state: Option<Entity<TextFieldState>>,
    _payload_sub: Option<Subscription>,
    payload: String,
    selected_policy: String,
    adding: bool,
    removing_rule: Option<String>,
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
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Settings | DomainKind::Proxies) {
                cx.notify();
            }
        });

        Self {
            store,
            commands,
            selected_rule_type: "DOMAIN-SUFFIX".to_owned(),
            payload_state: None,
            _payload_sub: None,
            payload: String::new(),
            selected_policy: "DIRECT".to_owned(),
            adding: false,
            removing_rule: None,
            error_message: None,
            _store_sub: store_sub,
        }
    }

    /// Returns all currently saved declarative quick rules from `SettingsSlice`.
    pub fn saved_rules(&self, cx: &App) -> Vec<String> {
        self.store.read(cx).settings().syncable.quick_rules.clone()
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
        self.adding || self.removing_rule.is_some()
    }

    /// Submits the manually composed quick rule via [`CommandDispatcher::request_add_quick_rule`].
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

        self.adding = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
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
                        let _ = weak.update(cx, |this, cx| {
                            this.adding = false;
                            this.payload.clear();
                            if let Some(state) = &this.payload_state {
                                state.update(cx, |editor, cx| {
                                    editor.set_value(String::new(), window, cx);
                                });
                            }
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        let msg = err.to_string();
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

    /// Removes `rule` via [`CommandDispatcher::request_remove_quick_rule`] with a busy guard
    /// and emits a snackbar notification upon completion.
    pub fn remove_rule(
        &mut self,
        rule: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_busy() {
            return false;
        }
        let rule = rule.into();
        if rule.trim().is_empty() {
            return false;
        }

        self.removing_rule = Some(rule.clone());
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_remove_quick_rule(rule.clone()).await;
                let _ = cx.update(|_, cx| match result {
                    Ok(()) => {
                        commands.notify_info(
                            rust_i18n::t!(
                                "activity.rules.quick_rules_removed_toast",
                                rule = rule.as_str()
                            )
                            .into_owned(),
                        );
                        let _ = weak.update(cx, |this, cx| {
                            this.removing_rule = None;
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        commands.notify_error(msg.clone());
                        let _ = weak.update(cx, |this, cx| {
                            this.removing_rule = None;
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
        let desired_placeholder =
            rust_i18n::t!("activity.rules.quick_rules_payload_placeholder").into_owned();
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
        rule: &str,
        tokens: &ThemeTokens,
        mono_font: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_busy = self.is_busy();
        let weak = cx.weak_entity();
        let rule_owned = rule.to_owned();
        let delete_btn = IconButton::new(
            SharedString::from(format!("quick-rule-delete-{idx}")),
            rust_i18n::t!("activity.rules.quick_rules_delete_tooltip", rule = rule).into_owned(),
            symbol_icon(Symbol::DELETE),
        )
        .size(ControlSize::ExtraSmall)
        .disabled(is_busy)
        .on_activate(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.remove_rule(rule_owned.clone(), window, cx);
            });
        });

        div()
            .id(SharedString::from(format!("quick-rule-saved-{idx}")))
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(12.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_xs()
                    .text_color(tokens.on_surface)
                    .child(rule.to_owned()),
            )
            .child(div().flex_none().child(delete_btn))
            .into_any_element()
    }
}

impl Render for QuickRulesManageSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let payload_state = self.ensure_payload_state(window, cx);
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let saved_rules = self.saved_rules(cx);
        let policies = self.policy_options(cx);
        let preview = self.preview_rule();
        let is_match_rule = self.selected_rule_type == "MATCH";
        let is_busy = self.is_busy();

        let mut type_chips = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, &rule_type) in MANUAL_QUICK_RULE_TYPES.iter().enumerate() {
            let is_selected = self.selected_rule_type == rule_type;
            let weak = cx.weak_entity();
            type_chips = type_chips.child(
                Chip::filter(("quick-rules-manage-type", idx), rule_type)
                    .selected(is_selected)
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
                Chip::filter(("quick-rules-manage-policy", idx), policy.clone())
                    .selected(is_selected)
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
        .leading_icon(symbol_icon(Symbol::ADD_CIRCLE))
        .disabled(preview.is_err() || is_busy)
        .on_activate(move |window, cx| {
            let _ = weak_add.update(cx, |this, cx| {
                this.add_rule(window, cx);
            });
        });

        let preview_text = match &preview {
            Ok(rule) => rule.clone(),
            Err(_) => format!(
                "{},{},{}",
                self.selected_rule_type,
                if is_match_rule {
                    ""
                } else if self.payload.trim().is_empty() {
                    "..."
                } else {
                    self.payload.trim()
                },
                self.selected_policy
            ),
        };

        let composer = div()
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.primary)
                    .child(rust_i18n::t!("activity.rules.quick_rules_add_section").into_owned()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("activity.rules.quick_rules_type_label").into_owned(),
                            ),
                    )
                    .child(type_chips),
            )
            .when(!is_match_rule, |el| {
                el.child(
                    TextField::outlined(
                        "quick-rules-manage-payload",
                        rust_i18n::t!("activity.rules.quick_rules_payload_label").into_owned(),
                        &payload_state,
                    )
                    .clearable(true)
                    .min_height(px(36.0)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("activity.quick_rule.policy_section").into_owned(),
                            ),
                    )
                    .child(policy_chips),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(tokens.surface_container)
                            .border_1()
                            .border_color(tokens.outline_variant)
                            .font_family(mono_font.clone())
                            .text_xs()
                            .text_color(if preview.is_ok() {
                                tokens.on_surface
                            } else {
                                tokens.on_surface_variant
                            })
                            .child(preview_text),
                    )
                    .child(div().flex_none().child(add_btn)),
            )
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
            });

        let saved_header = div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(tokens.on_surface_variant)
            .child(
                rust_i18n::t!(
                    "activity.rules.quick_rules_saved_count",
                    count = saved_rules.len()
                )
                .into_owned(),
            );

        let mut body = SheetBody::new().child(composer).child(saved_header);

        if saved_rules.is_empty() {
            body = body.child(
                EmptyState::new(
                    rust_i18n::t!("activity.rules.quick_rules_empty").into_owned(),
                    "",
                )
                .borderless(),
            );
        } else {
            for (idx, rule) in saved_rules.iter().enumerate() {
                body = body.child(self.render_saved_rule_row(idx, rule, &tokens, &mono_font, cx));
            }
        }

        div().id("quick-rules-manage-sheet").w_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_manual_quick_rule_handles_standard_and_match_rules() {
        assert_eq!(
            format_manual_quick_rule("domain-suffix", "github.com", "Proxy").unwrap(),
            "DOMAIN-SUFFIX,github.com,Proxy"
        );
        assert_eq!(
            format_manual_quick_rule("MATCH", "ignored", "DIRECT").unwrap(),
            "MATCH,DIRECT"
        );
        assert!(format_manual_quick_rule("DOMAIN", "   ", "DIRECT").is_err());
        assert!(format_manual_quick_rule("DOMAIN", "a,b", "DIRECT").is_err());
        assert!(format_manual_quick_rule("DOMAIN", "example.com", "  ").is_err());
    }
}
