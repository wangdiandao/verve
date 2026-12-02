//! Rules tab: virtualized routing rules list with keyword search, clipboard copy,
//! and scoped external rule providers side sheet.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_material::{
    Badge, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, TextField,
    TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProviderKind, RuleEntry, RuleProviderInfo};
use verve_core::{DomainKind, Revision};
use verve_ui_kit::{EmptyState, SheetBody, ThemeTokens, mono_font_family, theme_tokens};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::{ActivityView, contains_ignore_case, prepare_search_needle};

const RULE_ROW_HEIGHT_PX: f32 = 40.0;
const RULE_PROVIDERS_SHEET_WIDTH_PX: f32 = 460.0;

/// Formats a [`RuleEntry`] into its canonical Mihomo rule line
/// (`KIND,PAYLOAD,PROXY`, or `KIND,PROXY` when `payload` is empty).
pub fn format_rule_line(rule: &RuleEntry) -> String {
    if rule.payload.trim().is_empty() {
        format!("{},{}", rule.kind.trim(), rule.proxy.trim())
    } else {
        format!(
            "{},{},{}",
            rule.kind.trim(),
            rule.payload.trim(),
            rule.proxy.trim()
        )
    }
}

fn rule_matches(rule: &RuleEntry, needle: &str, needle_lower: Option<&str>) -> bool {
    contains_ignore_case(&rule.kind, needle, needle_lower)
        || contains_ignore_case(&rule.payload, needle, needle_lower)
        || contains_ignore_case(&rule.proxy, needle, needle_lower)
}

/// Filters `rules` using case-insensitive substring matching against `kind`, `payload`,
/// and `proxy`, preserving each entry's 1-based original rule index.
pub fn filter_rules(rules: &[RuleEntry], query: &str) -> Vec<(usize, RuleEntry)> {
    let (needle, needle_lower) = prepare_search_needle(query);
    let needle_lower = needle_lower.as_deref();
    rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| needle.is_empty() || rule_matches(rule, needle, needle_lower))
        .map(|(idx, rule)| (idx + 1, rule.clone()))
        .collect()
}

/// Copies `rule` to the system clipboard and emits an informational toast.
pub(crate) fn copy_rule_to_clipboard(rule: &RuleEntry, commands: &CommandDispatcher, cx: &mut App) {
    let line = format_rule_line(rule);
    cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
    commands.notify_info(
        rust_i18n::t!("activity.rules.copied_toast", rule = line.as_str()).into_owned(),
    );
}

fn dispatch_update_all_rule_providers(commands: &CommandDispatcher) {
    commands.update_all_providers(ProviderKind::Rule);
    commands.notify_info(rust_i18n::t!("activity.rules.providers_updating_all_toast").into_owned());
}

fn dispatch_update_rule_provider(commands: &CommandDispatcher, name: String) {
    commands.update_provider(ProviderKind::Rule, name.clone());
    commands.notify_info(
        rust_i18n::t!(
            "activity.rules.providers_updating_toast",
            name = name.as_str()
        )
        .into_owned(),
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RulesCacheKey {
    rules_rev: Revision,
    query: String,
}

struct RulesFilterCache {
    key: RulesCacheKey,
    filtered_indices: Arc<Vec<usize>>,
}

/// Scoped UI state owned by [`ActivityView`] for the Rules tab.
pub(crate) struct RulesTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    cache: Option<RulesFilterCache>,
    cache_rebuilds: usize,
    list_scroll: UniformListScrollHandle,
}

impl RulesTabState {
    pub(crate) fn new() -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            cache: None,
            cache_rebuilds: 0,
            list_scroll: UniformListScrollHandle::new(),
        }
    }

    pub(crate) fn query(&self) -> &str {
        &self.search_query
    }

    pub(crate) fn cache_rebuilds(&self) -> usize {
        self.cache_rebuilds
    }

    pub(crate) fn visible_rules(&self, rules: &[RuleEntry]) -> Vec<(usize, RuleEntry)> {
        filter_rules(rules, &self.search_query)
    }

    /// Returns `None` when the search query is empty (allowing zero-allocation direct indexing
    /// into `activity.rules[ix]`), or a cached `Arc<Vec<usize>>` of matching indices keyed by
    /// `(rules_rev, query)`.
    pub(crate) fn filtered_indices(
        &mut self,
        rules: &[RuleEntry],
        rules_rev: Revision,
    ) -> Option<Arc<Vec<usize>>> {
        let trimmed = self.search_query.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cache) = &self.cache
            && cache.key.rules_rev == rules_rev
            && cache.key.query == trimmed
        {
            return Some(Arc::clone(&cache.filtered_indices));
        }
        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let indices: Vec<usize> = rules
            .iter()
            .enumerate()
            .filter_map(|(idx, rule)| rule_matches(rule, needle, needle_lower).then_some(idx))
            .collect();
        let indices = Arc::new(indices);
        self.cache = Some(RulesFilterCache {
            key: RulesCacheKey {
                rules_rev,
                query: trimmed.to_owned(),
            },
            filtered_indices: Arc::clone(&indices),
        });
        self.cache_rebuilds = self.cache_rebuilds.saturating_add(1);
        Some(indices)
    }

    pub(crate) fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<ActivityView>,
    ) {
        let next = query.into();
        self.search_query = next.clone();
        let state = self.ensure_search_state(window, cx);
        state.update(cx, |editor, cx| {
            editor.set_value(next, window, cx);
        });
    }

    fn ensure_search_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<ActivityView>,
    ) -> Entity<TextFieldState> {
        let desired_placeholder = rust_i18n::t!("activity.rules.search_placeholder").into_owned();
        if let Some(state) = &self.search_state {
            if state.read(cx).presentation().placeholder().as_ref() != desired_placeholder.as_str()
            {
                state.update(cx, |editor, cx| {
                    editor.set_placeholder(desired_placeholder, window, cx);
                });
            }
            return state.clone();
        }

        let initial_query = self.search_query.clone();
        let state = cx.new(|cx| {
            let mut editor = TextFieldState::new(window, cx)
                .placeholder(desired_placeholder)
                .clean_on_escape();
            if !initial_query.is_empty() {
                editor.set_value(initial_query, window, cx);
            }
            editor
        });
        let sub = cx.subscribe(&state, |this, state, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Change) {
                let next = state.read(cx).value().to_string();
                if this.rules_state.search_query != next {
                    this.rules_state.search_query = next;
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }
}

/// Opens the scoped [`RuleProvidersSheet`] (`460px`) in `shell`.
pub(crate) fn open_rule_providers_sheet(
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: &ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<RuleProvidersSheet> {
    let title = rust_i18n::t!("activity.rules.providers_title").into_owned();
    let sheet = cx.new(|cx| RuleProvidersSheet::new(store, commands, cx));
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into()).width(px(RULE_PROVIDERS_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

/// Renders the full Rules tab (toolbar with search, count pill, Rule Providers, Refresh,
/// and virtualized rule rows).
pub(crate) fn render_rules_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> AnyElement {
    let search_state = view.rules_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let store = view.store.read(cx);
    let kernel_running = store.runtime().kernel_running;
    let activity = store.activity().clone();
    let total_count = activity.rules.len();
    let provider_count = activity.rule_providers.len();
    let filtered_indices = view
        .rules_state
        .filtered_indices(&activity.rules, activity.rules_rev);
    let visible_count = filtered_indices
        .as_ref()
        .map_or(total_count, |indices| indices.len());

    let search_field = div().flex_1().min_w(px(180.0)).max_w(px(360.0)).child(
        TextField::outlined(
            "activity-rules-search",
            rust_i18n::t!("activity.rules.search_label").into_owned(),
            &search_state,
        )
        .show_label(false)
        .leading(symbol_icon(Symbol::SEARCH))
        .clearable(true)
        .clear_label(rust_i18n::t!("activity.rules.clear_search").into_owned())
        .min_height(px(34.0)),
    );

    let count_text = if visible_count == total_count {
        rust_i18n::t!("activity.rules.count_total", count = total_count).into_owned()
    } else {
        rust_i18n::t!(
            "activity.rules.count_filtered",
            visible = visible_count,
            total = total_count
        )
        .into_owned()
    };
    let count_pill = div()
        .px(px(8.0))
        .py(px(3.0))
        .rounded_full()
        .bg(tokens.surface_container_high)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(tokens.on_surface_variant)
        .child(count_text);

    let providers_view = cx.weak_entity();
    let mut providers_btn = Button::new(
        "activity-rules-providers",
        rust_i18n::t!("activity.rules.providers_btn").into_owned(),
    )
    .size(ControlSize::Small)
    .variant(ButtonVariant::Outlined)
    .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
    .on_activate(move |window, cx| {
        let _ = providers_view.update(cx, |this, cx| {
            this.open_rule_providers_sheet(window, cx);
        });
    });
    if provider_count > 0 {
        providers_btn = providers_btn.trailing_icon(Badge::standalone_count(provider_count, 99));
    }

    let refresh_cmd = view.commands.clone();
    let refresh_btn = IconButton::new(
        "activity-rules-refresh",
        rust_i18n::t!("activity.refresh_rules").into_owned(),
        symbol_icon(Symbol::REFRESH),
    )
    .size(ControlSize::Small)
    .variant(IconButtonVariant::Outlined)
    .disabled(!kernel_running)
    .on_activate(move |_, _| {
        refresh_cmd.refresh_rules();
    });

    let toolbar = div()
        .flex_none()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(200.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(search_field)
                .child(count_pill),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(providers_btn)
                .child(refresh_btn),
        );

    let list_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(rust_i18n::t!("activity.rules.empty_title").into_owned(), "")
                    .borderless(),
            )
            .into_any_element()
    } else if visible_count == 0 {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(
                    rust_i18n::t!("activity.rules.search_empty_title").into_owned(),
                    "",
                )
                .borderless(),
            )
            .into_any_element()
    } else {
        let rules = Arc::clone(&activity.rules);
        let indices = filtered_indices;
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_commands = view.commands.clone();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                uniform_list("activity-rules-list", visible_count, move |range, _, _| {
                    range
                        .map(|ix| {
                            let src_idx = indices.as_ref().map_or(ix, |v| v[ix]);
                            render_rule_row(
                                ix,
                                src_idx,
                                &rules,
                                &row_tokens,
                                &row_mono,
                                &row_commands,
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.rules_state.list_scroll)
                .size_full(),
            )
            .into_any_element()
    };

    let list_card = div()
        .flex_1()
        .min_h(px(240.0))
        .w_full()
        .rounded(px(12.0))
        .bg(tokens.surface_container_low)
        .border_1()
        .border_color(tokens.outline_variant)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(list_body);

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(toolbar)
        .child(list_card)
        .into_any_element()
}

fn render_rule_row(
    ix: usize,
    src_idx: usize,
    rules: &Arc<Vec<RuleEntry>>,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    commands: &CommandDispatcher,
) -> AnyElement {
    let rule = &rules[src_idx];
    let rule_num = src_idx + 1;
    let copy_rules = Arc::clone(rules);
    let copy_cmd = commands.clone();
    let copy_btn = IconButton::new(
        SharedString::from(format!("activity-rule-copy-{ix}")),
        rust_i18n::t!("activity.rules.copy_tooltip").into_owned(),
        symbol_icon(Symbol::CONTENT_COPY),
    )
    .size(ControlSize::ExtraSmall)
    .on_activate(move |_, cx| {
        if let Some(rule) = copy_rules.get(src_idx) {
            copy_rule_to_clipboard(rule, &copy_cmd, cx);
        }
    });

    let hover_bg = tokens.surface_container;
    let payload_is_empty = rule.payload.trim().is_empty();

    div()
        .id(("activity-rule-row", ix))
        .w_full()
        .h(px(RULE_ROW_HEIGHT_PX))
        .px(px(12.0))
        .border_b_1()
        .border_color(tokens.outline_variant)
        .hover(move |style| style.bg(hover_bg))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .w(px(52.0))
                .flex_none()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(format!("#{rule_num}")),
        )
        .child(
            div()
                .flex_none()
                .px(px(8.0))
                .py(px(2.0))
                .rounded_full()
                .bg(tokens.secondary_container)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_secondary_container)
                .child(rule.kind.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(if payload_is_empty {
                    tokens.on_surface_variant
                } else {
                    tokens.on_surface
                })
                .child(if payload_is_empty {
                    "--".to_owned()
                } else {
                    rule.payload.clone()
                }),
        )
        .child(
            div()
                .flex_none()
                .px(px(8.0))
                .py(px(2.0))
                .rounded_full()
                .bg(tokens.primary_container)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_primary_container)
                .child(rule.proxy.clone()),
        )
        .child(div().flex_none().child(copy_btn))
        .into_any_element()
}

/// Scoped `460px` right-hand side sheet displaying external rule providers
/// (`ActivitySlice::rule_providers`) and per-provider / bulk update actions.
pub struct RuleProvidersSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    _store_sub: Subscription,
}

impl RuleProvidersSheet {
    /// Creates a new [`RuleProvidersSheet`] subscribed to `Activity`, `Runtime`, and `Settings`.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Activity | DomainKind::Runtime | DomainKind::Settings
            ) {
                cx.notify();
            }
        });
        Self {
            store,
            commands,
            _store_sub: store_sub,
        }
    }

    /// Dispatches an update for all external rule providers and emits an info toast.
    pub fn update_all_providers(&self) {
        dispatch_update_all_rule_providers(&self.commands);
    }

    /// Dispatches an update for a single external rule provider and emits an info toast.
    pub fn update_provider(&self, name: impl Into<String>) {
        dispatch_update_rule_provider(&self.commands, name.into());
    }

    fn render_provider_card(
        &self,
        idx: usize,
        provider: &RuleProviderInfo,
        kernel_running: bool,
        tokens: &ThemeTokens,
    ) -> AnyElement {
        let name = provider.name.clone();
        let update_cmd = self.commands.clone();
        let update_name = name.clone();
        let update_btn = IconButton::new(
            SharedString::from(format!("rule-provider-update-{idx}")),
            rust_i18n::t!(
                "activity.rules.providers_update_tooltip",
                name = name.as_str()
            )
            .into_owned(),
            symbol_icon(Symbol::REFRESH),
        )
        .size(ControlSize::ExtraSmall)
        .disabled(!kernel_running)
        .on_activate(move |_, _| {
            dispatch_update_rule_provider(&update_cmd, update_name.clone());
        });

        let top_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(name),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.primary_container)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_primary_container)
                            .child(provider.behavior.clone()),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.secondary_container)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_secondary_container)
                            .child(provider.vehicle_type.clone()),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.surface_container_high)
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!(
                                    "activity.rules.providers_rule_count",
                                    count = provider.rule_count
                                )
                                .into_owned(),
                            ),
                    ),
            )
            .child(div().flex_none().child(update_btn));

        let mut card = div()
            .id(SharedString::from(format!("rule-provider-card-{idx}")))
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_row);

        if let Some(updated_at) = provider
            .updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            card = card.child(
                div().text_xs().text_color(tokens.on_surface_variant).child(
                    rust_i18n::t!("activity.rules.providers_updated_at", time = updated_at)
                        .into_owned(),
                ),
            );
        }

        card.into_any_element()
    }
}

impl Render for RuleProvidersSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let store = self.store.read(cx);
        let kernel_running = store.runtime().kernel_running;
        let providers = store.activity().rule_providers.clone();

        let update_all_cmd = self.commands.clone();
        let update_all_btn = Button::new(
            "rule-providers-update-all",
            rust_i18n::t!("activity.rules.providers_update_all").into_owned(),
        )
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .disabled(providers.is_empty() || !kernel_running)
        .on_activate(move |_, _| {
            dispatch_update_all_rule_providers(&update_all_cmd);
        });

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(
                        rust_i18n::t!("activity.rules.providers_count", count = providers.len())
                            .into_owned(),
                    ),
            )
            .child(update_all_btn);

        let mut body = SheetBody::new().child(header);

        if providers.is_empty() {
            body = body.child(
                EmptyState::new(
                    rust_i18n::t!("activity.rules.providers_empty").into_owned(),
                    "",
                )
                .borderless(),
            );
        } else {
            for (idx, provider) in providers.iter().enumerate() {
                body =
                    body.child(self.render_provider_card(idx, provider, kernel_running, &tokens));
            }
        }

        div().id("rule-providers-sheet").w_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_rule_line_handles_payload_and_match_rule() {
        let with_payload = RuleEntry {
            kind: "DOMAIN-SUFFIX".into(),
            payload: "github.com".into(),
            proxy: "Proxy".into(),
        };
        assert_eq!(
            format_rule_line(&with_payload),
            "DOMAIN-SUFFIX,github.com,Proxy"
        );

        let match_rule = RuleEntry {
            kind: "MATCH".into(),
            payload: String::new(),
            proxy: "DIRECT".into(),
        };
        assert_eq!(format_rule_line(&match_rule), "MATCH,DIRECT");
    }

    #[test]
    fn filter_rules_matches_kind_payload_proxy_and_preserves_original_index() {
        let rules = vec![
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "github.com".into(),
                proxy: "Proxy".into(),
            },
            RuleEntry {
                kind: "IP-CIDR".into(),
                payload: "10.0.0.0/8".into(),
                proxy: "DIRECT".into(),
            },
            RuleEntry {
                kind: "MATCH".into(),
                payload: String::new(),
                proxy: "Fallback".into(),
            },
        ];

        assert_eq!(filter_rules(&rules, "").len(), 3);

        let by_kind = filter_rules(&rules, "ip-cidr");
        assert_eq!(by_kind.len(), 1);
        assert_eq!(by_kind[0].0, 2);
        assert_eq!(by_kind[0].1.payload, "10.0.0.0/8");

        let by_payload = filter_rules(&rules, "GITHUB");
        assert_eq!(by_payload.len(), 1);
        assert_eq!(by_payload[0].0, 1);

        let by_proxy = filter_rules(&rules, "fallback");
        assert_eq!(by_proxy.len(), 1);
        assert_eq!(by_proxy[0].0, 3);
    }
}
