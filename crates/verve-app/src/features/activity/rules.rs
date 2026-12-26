//! Rules tab: Concept C borderless `24px` tonal virtualized routing rules list with crisp
//! `TonalPill`s, click-to-copy row action, target-policy filter chips, contextual bottom
//! [`FloatingActionDock`], jump-to-proxy-group, quick rules manager, and floating
//! [`RuleProvidersSheet`] with [`MorphLoader`] refresh indicators.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, Global, InteractiveElement,
    IntoElement, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder, px,
    uniform_list,
};
use gpui_material::theme::ColorRole;
use gpui_material::{
    Badge, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Scrollbar, Text,
    TextFieldEvent, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProviderKind, ProxyGroup, RuleEntry, RuleProviderInfo};
use verve_core::{CoreError, DomainKind, Revision, RuleProviderUpdateState};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, MorphLoader, RelativeTimeLabels, SegmentedGroup,
    SegmentedRow, SheetBody, ThemeTokens, TonalPill, TonalPillTone, ToolbarScrollState,
    format_relative_time, format_unix_datetime, mono_font_family, parse_rfc3339_unix_secs,
    theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::i18n::{AppLocale, current_locale};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::{
    ActivityView, cmp_ignore_case, contains_ignore_case, dock_scroll_behavior,
    prepare_search_needle, render_collapsible_search_bar, render_dock_icon_button,
    render_row_icon_button, tonal_filter_chip,
};

const RULE_ROW_HEIGHT_PX: f32 = 48.0;
const RULE_PROVIDERS_SHEET_WIDTH_PX: f32 = 460.0;
const MAX_TARGET_FILTER_CHIPS: usize = 12;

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

fn rule_matches_target(rule: &RuleEntry, target: Option<&str>) -> bool {
    match target.map(str::trim).filter(|t| !t.is_empty()) {
        Some(expected) => rule.proxy.trim() == expected,
        None => true,
    }
}

fn rule_target_tone(target: &str) -> TonalPillTone {
    let normalized = target.trim();
    if normalized.eq_ignore_ascii_case("DIRECT") {
        TonalPillTone::Success
    } else if normalized.eq_ignore_ascii_case("REJECT")
        || normalized.eq_ignore_ascii_case("REJECT-DROP")
    {
        TonalPillTone::Error
    } else {
        TonalPillTone::Primary
    }
}

/// Collects distinct non-empty target policies present in `rules`, ordered by rule count
/// descending (breaking ties case-insensitively by target name) and capped at `max_buckets`.
pub fn collect_rule_target_buckets(
    rules: &[RuleEntry],
    max_buckets: usize,
) -> Vec<(String, usize)> {
    if max_buckets == 0 {
        return Vec::new();
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for rule in rules {
        let target = rule.proxy.trim();
        if !target.is_empty() {
            *counts.entry(target).or_insert(0) += 1;
        }
    }
    let mut buckets: Vec<(String, usize)> = counts
        .into_iter()
        .map(|(target, count)| (target.to_owned(), count))
        .collect();
    buckets.sort_by(|(a_name, a_count), (b_name, b_count)| {
        b_count
            .cmp(a_count)
            .then_with(|| cmp_ignore_case(a_name, b_name))
            .then_with(|| a_name.cmp(b_name))
    });
    buckets.truncate(max_buckets);
    buckets
}

/// Filters `rules` by optional exact target policy and case-insensitive substring matching against
/// `kind`, `payload`, and `proxy`, preserving each entry's 1-based original rule index.
pub fn filter_rules_with_target(
    rules: &[RuleEntry],
    query: &str,
    target: Option<&str>,
) -> Vec<(usize, RuleEntry)> {
    let (needle, needle_lower) = prepare_search_needle(query);
    let needle_lower = needle_lower.as_deref();
    rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| {
            rule_matches_target(rule, target)
                && (needle.is_empty() || rule_matches(rule, needle, needle_lower))
        })
        .map(|(idx, rule)| (idx + 1, rule.clone()))
        .collect()
}

/// Filters `rules` using case-insensitive substring matching against `kind`, `payload`,
/// and `proxy`, preserving each entry's 1-based original rule index.
pub fn filter_rules(rules: &[RuleEntry], query: &str) -> Vec<(usize, RuleEntry)> {
    filter_rules_with_target(rules, query, None)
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
    target_filter: Option<String>,
}

struct RulesFilterCache {
    key: RulesCacheKey,
    filtered_indices: Arc<Vec<usize>>,
}

type RuleTargetBuckets = Arc<Vec<(String, usize)>>;

/// Private pure-data session state for the Rules tab.
///
/// Stored as a module-local GPUI [`Global`] so filter preferences survive route switches without
/// retaining any `Entity` or `TelemetryLease` across unmounts.
#[derive(Debug, Clone, Default)]
struct RulesSession {
    search_query: String,
    search_open: bool,
    target_filter: Option<String>,
}

impl Global for RulesSession {}

/// Scoped UI state owned by [`ActivityView`] for the Rules tab.
pub(crate) struct RulesTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    search_open: bool,
    target_filter: Option<String>,
    cache: Option<RulesFilterCache>,
    cache_rebuilds: usize,
    target_buckets_cache: Option<(Revision, RuleTargetBuckets)>,
    jumpable_groups_cache: Option<(Revision, Arc<HashSet<String>>)>,
    known_providers_cache: Option<(Revision, Arc<HashSet<String>>)>,
    list_scroll: UniformListScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
}

impl RulesTabState {
    pub(crate) fn new(cx: &mut Context<ActivityView>) -> Self {
        let session = cx.try_global::<RulesSession>().cloned().unwrap_or_default();
        Self {
            search_state: None,
            _search_sub: None,
            search_query: session.search_query,
            search_open: session.search_open,
            target_filter: session.target_filter,
            cache: None,
            cache_rebuilds: 0,
            target_buckets_cache: None,
            jumpable_groups_cache: None,
            known_providers_cache: None,
            list_scroll: UniformListScrollHandle::new(),
            dock_scroll_state: cx.new(|_| ToolbarScrollState::new()),
        }
    }

    fn persist_session(&self, cx: &mut App) {
        cx.set_global(RulesSession {
            search_query: self.search_query.clone(),
            search_open: self.search_open,
            target_filter: self.target_filter.clone(),
        });
    }

    pub(crate) fn is_search_open(&self) -> bool {
        self.search_open || !self.search_query.is_empty()
    }

    pub(crate) fn open_search(&mut self, window: &mut Window, cx: &mut Context<ActivityView>) {
        self.search_open = true;
        self.persist_session(cx);
        let state = self.ensure_search_state(window, cx);
        state.update(cx, |editor, cx| {
            editor.focus(window, cx);
        });
    }

    pub(crate) fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<ActivityView>) {
        if self.is_search_open() {
            self.search_open = false;
            if !self.search_query.is_empty() {
                self.set_query("", window, cx);
            } else {
                self.persist_session(cx);
            }
        } else {
            self.open_search(window, cx);
        }
    }

    /// Returns cached known rule provider names keyed by `rules_rev` for O(1) `RULE-SET` lookups.
    pub(crate) fn cached_known_providers(
        &mut self,
        providers: &[RuleProviderInfo],
        rules_rev: Revision,
    ) -> Arc<HashSet<String>> {
        if let Some((rev, set)) = &self.known_providers_cache
            && *rev == rules_rev
        {
            return Arc::clone(set);
        }
        let set: Arc<HashSet<String>> = Arc::new(
            providers
                .iter()
                .map(|p| p.name.trim().to_owned())
                .filter(|n| !n.is_empty())
                .collect(),
        );
        self.known_providers_cache = Some((rules_rev, Arc::clone(&set)));
        set
    }

    /// Returns cached target-policy filter buckets keyed by `rules_rev`, avoiding O(R) full-table
    /// aggregation scans on every search keystroke or chip toggle.
    pub(crate) fn cached_target_buckets(
        &mut self,
        rules: &[RuleEntry],
        rules_rev: Revision,
    ) -> RuleTargetBuckets {
        if let Some((rev, buckets)) = &self.target_buckets_cache
            && *rev == rules_rev
        {
            return Arc::clone(buckets);
        }
        let buckets = Arc::new(collect_rule_target_buckets(rules, MAX_TARGET_FILTER_CHIPS));
        self.target_buckets_cache = Some((rules_rev, Arc::clone(&buckets)));
        buckets
    }

    /// Returns cached visible proxy group names keyed by `proxies_rev`.
    pub(crate) fn cached_jumpable_groups(
        &mut self,
        groups: &[ProxyGroup],
        proxies_rev: Revision,
    ) -> Arc<HashSet<String>> {
        if let Some((rev, set)) = &self.jumpable_groups_cache
            && *rev == proxies_rev
        {
            return Arc::clone(set);
        }
        let set: Arc<HashSet<String>> = Arc::new(
            groups
                .iter()
                .filter(|g| !g.hidden)
                .map(|g| g.name.clone())
                .collect(),
        );
        self.jumpable_groups_cache = Some((proxies_rev, Arc::clone(&set)));
        set
    }

    pub(crate) fn query(&self) -> &str {
        &self.search_query
    }

    pub(crate) fn target_filter(&self) -> Option<&str> {
        self.target_filter.as_deref()
    }

    pub(crate) fn set_target_filter(&mut self, target: Option<String>, cx: &mut App) -> bool {
        let normalized = target
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        if self.target_filter != normalized {
            self.target_filter = normalized;
            self.persist_session(cx);
            true
        } else {
            false
        }
    }

    pub(crate) fn cache_rebuilds(&self) -> usize {
        self.cache_rebuilds
    }

    pub(crate) fn visible_rules(&self, rules: &[RuleEntry]) -> Vec<(usize, RuleEntry)> {
        filter_rules_with_target(rules, &self.search_query, self.target_filter.as_deref())
    }

    /// Returns `None` when both the search query and target filter are empty (allowing
    /// zero-allocation direct indexing into `activity.rules[ix]`), or a cached `Arc<Vec<usize>>`
    /// of matching indices keyed by `(rules_rev, query, target_filter)`.
    pub(crate) fn filtered_indices(
        &mut self,
        rules: &[RuleEntry],
        rules_rev: Revision,
    ) -> Option<Arc<Vec<usize>>> {
        let trimmed = self.search_query.trim();
        let target = self.target_filter.as_deref();
        if trimmed.is_empty() && target.is_none() {
            return None;
        }
        if let Some(cache) = &self.cache
            && cache.key.rules_rev == rules_rev
            && cache.key.query == trimmed
            && cache.key.target_filter.as_deref() == target
        {
            return Some(Arc::clone(&cache.filtered_indices));
        }
        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let indices: Vec<usize> = rules
            .iter()
            .enumerate()
            .filter_map(|(idx, rule)| {
                (rule_matches_target(rule, target)
                    && (needle.is_empty() || rule_matches(rule, needle, needle_lower)))
                .then_some(idx)
            })
            .collect();
        let indices = Arc::new(indices);
        self.cache = Some(RulesFilterCache {
            key: RulesCacheKey {
                rules_rev,
                query: trimmed.to_owned(),
                target_filter: self.target_filter.clone(),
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
        if !next.is_empty() {
            self.search_open = true;
        }
        self.search_query = next.clone();
        self.persist_session(cx);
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
                    this.rules_state.persist_session(cx);
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }
}

/// Opens the scoped [`RuleProvidersSheet`] (`460px`) in `shell`, optionally highlighting `highlight`.
pub(crate) fn open_rule_providers_sheet_focused(
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: &ShellHandle,
    highlight: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<RuleProvidersSheet> {
    let title = rust_i18n::t!("activity.rules.providers_title").into_owned();
    let sheet = cx.new(|cx| RuleProvidersSheet::new_with_highlight(store, commands, highlight, cx));
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into()).width(px(RULE_PROVIDERS_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

/// Opens the scoped [`RuleProvidersSheet`] (`460px`) in `shell`.
pub(crate) fn open_rule_providers_sheet(
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: &ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<RuleProvidersSheet> {
    open_rule_providers_sheet_focused(store, commands, shell, None, window, cx)
}

/// Renders the Rules tab body (target-policy chips + count pill + borderless `24px` tonal
/// virtualized rule list) and its contextual bottom [`FloatingActionDock`].
pub(crate) fn render_rules_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> (AnyElement, AnyElement) {
    let search_state = view.rules_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let (kernel_running, activity, proxies, quick_rules_count) = {
        let store = view.store.read(cx);
        (
            store.runtime().kernel_running,
            store.activity().clone(),
            store.proxies().clone(),
            store
                .settings()
                .syncable
                .quick_rules
                .iter()
                .filter(|rule| {
                    rule.profile_id.is_none()
                        || rule.profile_id == store.profiles().active_profile_id
                })
                .count(),
        )
    };
    let jumpable_groups = view
        .rules_state
        .cached_jumpable_groups(&proxies.groups, proxies.revision);
    let known_providers = view
        .rules_state
        .cached_known_providers(&activity.rule_providers, activity.rules_rev);
    let total_count = activity.rules.len();
    let provider_count = activity.rule_providers.len();
    let active_target = view.rules_state.target_filter().map(str::to_owned);
    let has_filters = !view.rules_state.query().trim().is_empty() || active_target.is_some();
    let target_buckets = view
        .rules_state
        .cached_target_buckets(&activity.rules, activity.rules_rev);
    let filtered_indices = view
        .rules_state
        .filtered_indices(&activity.rules, activity.rules_rev);
    let visible_count = filtered_indices
        .as_ref()
        .map_or(total_count, |indices| indices.len());

    // 1. Target-policy filter strip + inline rule count pill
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
    let count_pill = TonalPill::new(count_text).tone(TonalPillTone::Neutral);

    let mut chips = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0));

    if !target_buckets.is_empty() || active_target.is_some() {
        let all_view = cx.weak_entity();
        chips = chips.child(
            tonal_filter_chip(
                "activity-rules-target-all",
                rust_i18n::t!("activity.rules.filter_all").into_owned(),
                active_target.is_none(),
                tokens,
            )
            .on_change(move |_, _, cx| {
                let _ = all_view.update(cx, |this, cx| {
                    this.set_rules_target_filter(None, cx);
                });
            }),
        );

        let mut active_rendered = active_target.is_none();
        for (idx, (target, count)) in target_buckets.iter().enumerate() {
            let is_selected = active_target.as_deref() == Some(target.as_str());
            if is_selected {
                active_rendered = true;
            }
            let chip_view = cx.weak_entity();
            let target_name = target.clone();
            chips = chips.child(
                tonal_filter_chip(
                    ("activity-rules-target", idx),
                    format!("{target} ({count})"),
                    is_selected,
                    tokens,
                )
                .on_change(move |_, _, cx| {
                    let _ = chip_view.update(cx, |this, cx| {
                        let next = if is_selected {
                            None
                        } else {
                            Some(target_name.clone())
                        };
                        this.set_rules_target_filter(next, cx);
                    });
                }),
            );
        }

        if !active_rendered && let Some(extra_target) = active_target {
            let chip_view = cx.weak_entity();
            chips = chips.child(
                tonal_filter_chip("activity-rules-target-active", extra_target, true, tokens)
                    .on_change(move |_, _, cx| {
                        let _ = chip_view.update(cx, |this, cx| {
                            this.set_rules_target_filter(None, cx);
                        });
                    }),
            );
        }
    }

    let search_open = view.rules_state.is_search_open();

    let filter_strip = div()
        .flex_none()
        .w_full()
        .px(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(chips)
        .child(count_pill);

    let collapsible_search = render_collapsible_search_bar(
        "activity-rules-search",
        rust_i18n::t!("activity.rules.search_label").into_owned(),
        rust_i18n::t!("activity.rules.clear_search").into_owned(),
        search_open,
        &search_state,
        tokens,
        window,
        cx,
    );

    let header_block = div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .child(filter_strip)
        .child(collapsible_search);

    // 2. Borderless 24px tonal data surface (surface_container_lowest, zero 1px gray box grids)
    let list_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(220.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyCanvas::new(rust_i18n::t!("activity.rules.empty_title").into_owned())
                    .icon(symbol_icon(Symbol::RULE).size(px(28.0))),
            )
            .into_any_element()
    } else if visible_count == 0 {
        let mut empty =
            EmptyCanvas::new(rust_i18n::t!("activity.rules.search_empty_title").into_owned())
                .icon(symbol_icon(Symbol::SEARCH).size(px(28.0)));
        if has_filters {
            let clear_view = cx.weak_entity();
            empty = empty.action(
                Button::tonal(
                    "activity-rules-empty-clear",
                    rust_i18n::t!("activity.rules.clear_search").into_owned(),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = clear_view.update(cx, |this, cx| {
                        this.set_rules_query("", window, cx);
                        this.set_rules_target_filter(None, cx);
                    });
                }),
            );
        }
        div()
            .flex_1()
            .min_h(px(220.0))
            .flex()
            .items_center()
            .justify_center()
            .child(empty)
            .into_any_element()
    } else {
        let rules = Arc::clone(&activity.rules);
        let indices = filtered_indices;
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_commands = view.commands.clone();
        let row_shell = view.shell.clone();
        let row_store = view.store.clone();
        let row_groups = jumpable_groups;
        let row_providers = known_providers;
        let copy_tooltip: SharedString = rust_i18n::t!("activity.rules.copy_tooltip")
            .into_owned()
            .into();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .py(px(8.0))
            .child(
                uniform_list("activity-rules-list", visible_count, move |range, _, _| {
                    range
                        .map(|ix| {
                            let src_idx = indices.as_ref().map_or(ix, |v| v[ix]);
                            render_rule_row(
                                ix,
                                src_idx,
                                &rules,
                                &row_groups,
                                &row_providers,
                                &row_tokens,
                                &row_mono,
                                &row_store,
                                &row_commands,
                                &row_shell,
                                &copy_tooltip,
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.rules_state.list_scroll)
                .size_full(),
            )
            .child(Scrollbar::vertical(
                "activity-rules-scrollbar",
                &view.rules_state.list_scroll,
            ))
            .into_any_element()
    };

    let data_surface = div()
        .flex_1()
        .min_h(px(240.0))
        .w_full()
        .rounded(px(24.0))
        .bg(tokens.surface_container_low)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(list_body);

    let body = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(header_block)
        .child(data_surface)
        .into_any_element();

    // 3. Minimal contextual bottom FloatingActionDock with scroll-aware hide/reveal
    let search_toggle_view = cx.weak_entity();
    let search_toggle_btn = render_dock_icon_button(
        "activity-rules-search-toggle",
        "activity-rules-search-toggle-tip",
        rust_i18n::t!("activity.search_toggle").into_owned(),
        Symbol::SEARCH,
        search_open,
        false,
        false,
        move |window, cx| {
            let _ = search_toggle_view.update(cx, |this, cx| {
                this.toggle_active_search(window, cx);
            });
        },
    );

    let providers_view = cx.weak_entity();
    let mut providers_btn = Button::tonal(
        "activity-rules-providers",
        rust_i18n::t!("activity.rules.providers_btn").into_owned(),
    )
    .size(ControlSize::Small)
    .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
    .on_activate(move |window, cx| {
        let _ = providers_view.update(cx, |this, cx| {
            this.open_rule_providers_sheet(window, cx);
        });
    });
    if provider_count > 0 {
        providers_btn = providers_btn.trailing_icon(Badge::standalone_count(provider_count, 99));
    }

    let fragments_view = cx.weak_entity();
    let fragments_btn = Button::tonal(
        "activity-rule-fragments",
        rust_i18n::t!("activity.rules.fragment_title").into_owned(),
    )
    .size(ControlSize::Small)
    .leading_icon(symbol_icon(Symbol::LAYERS))
    .on_activate(move |window, cx| {
        let _ = fragments_view.update(cx, |this, cx| this.open_fragments(window, cx));
    });
    let quick_rules_view = cx.weak_entity();
    let mut quick_rules_btn = Button::tonal(
        "activity-rules-quick-rules",
        rust_i18n::t!("activity.rules.quick_rules_btn").into_owned(),
    )
    .size(ControlSize::Small)
    .leading_icon(symbol_icon(Symbol::BOLT))
    .on_activate(move |window, cx| {
        let _ = quick_rules_view.update(cx, |this, cx| {
            this.open_quick_rules_manage_sheet(window, cx);
        });
    });
    if quick_rules_count > 0 {
        quick_rules_btn =
            quick_rules_btn.trailing_icon(Badge::standalone_count(quick_rules_count, 99));
    }

    let refresh_cmd = view.commands.clone();
    let refresh_btn = render_dock_icon_button(
        "activity-rules-refresh",
        "activity-rules-refresh-tip",
        rust_i18n::t!("activity.refresh_rules").into_owned(),
        Symbol::REFRESH,
        false,
        false,
        !kernel_running,
        move |_, _| {
            refresh_cmd.refresh_rules();
        },
    );

    let list_base_scroll = view.rules_state.list_scroll.0.borrow().base_handle.clone();
    let dock = FloatingActionDock::new(
        "activity-rules-dock",
        rust_i18n::t!("activity.tab.rules").into_owned(),
    )
    .bottom_offset(px(20.0))
    .track_scroll(&list_base_scroll)
    .scroll_state(&view.rules_state.dock_scroll_state)
    .scroll_behavior(dock_scroll_behavior())
    .child(search_toggle_btn)
    .child(DockDivider::new())
    .child(providers_btn)
    .child(quick_rules_btn)
    .child(fragments_btn)
    .child(refresh_btn)
    .into_any_element();

    (body, dock)
}

#[allow(clippy::too_many_arguments)]
fn render_rule_row(
    ix: usize,
    src_idx: usize,
    rules: &Arc<Vec<RuleEntry>>,
    jumpable_groups: &Arc<HashSet<String>>,
    known_providers: &Arc<HashSet<String>>,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    store: &Entity<UiStore>,
    commands: &CommandDispatcher,
    shell: &ShellHandle,
    copy_tooltip: &SharedString,
) -> AnyElement {
    let rule = &rules[src_idx];
    let rule_num = src_idx + 1;
    let target_group = rule.proxy.trim();
    let payload_trimmed = rule.payload.trim();
    let locate_provider_btn = (rule.kind.trim().eq_ignore_ascii_case("RULE-SET")
        && known_providers.contains(payload_trimmed))
    .then(|| {
        let locate_store = store.clone();
        let locate_cmd = commands.clone();
        let locate_shell = shell.clone();
        let provider_name = payload_trimmed.to_owned();
        render_row_icon_button(
            format!("activity-rule-locate-provider-{ix}"),
            format!("activity-rule-locate-provider-{ix}-tip"),
            rust_i18n::t!(
                "activity.rules.locate_provider_tooltip",
                name = payload_trimmed
            )
            .into_owned(),
            Symbol::MY_LOCATION,
            false,
            move |window, cx| {
                open_rule_providers_sheet_focused(
                    locate_store.clone(),
                    locate_cmd.clone(),
                    &locate_shell,
                    Some(provider_name.clone()),
                    window,
                    cx,
                );
            },
        )
    });
    let jump_btn = jumpable_groups.contains(target_group).then(|| {
        let jump_shell = shell.clone();
        let group_name = target_group.to_owned();
        render_row_icon_button(
            format!("activity-rule-jump-{ix}"),
            format!("activity-rule-jump-{ix}-tip"),
            rust_i18n::t!("activity.rules.jump_to_group_tooltip", group = target_group)
                .into_owned(),
            Symbol::OPEN_IN_NEW,
            false,
            move |window, cx| {
                jump_shell.navigate_to_proxy_group(group_name.clone(), window, cx);
            },
        )
    });

    let row_rules = Arc::clone(rules);
    let row_cmd = commands.clone();

    let copy_rules = Arc::clone(rules);
    let copy_cmd = commands.clone();
    let copy_btn = render_row_icon_button(
        format!("activity-rule-copy-{ix}"),
        format!("activity-rule-copy-{ix}-tip"),
        copy_tooltip.clone(),
        Symbol::CONTENT_COPY,
        false,
        move |_, cx| {
            if let Some(rule) = copy_rules.get(src_idx) {
                copy_rule_to_clipboard(rule, &copy_cmd, cx);
            }
        },
    );

    let hover_bg = tokens.surface_container;
    let payload_is_empty = rule.payload.trim().is_empty();
    let target_tone = rule_target_tone(&rule.proxy);

    div()
        .w_full()
        .h(px(RULE_ROW_HEIGHT_PX))
        .px(px(8.0))
        .py(px(2.0))
        .child(
            div()
                .id(("activity-rule-row", ix))
                .size_full()
                .px(px(14.0))
                .rounded(px(14.0))
                .hover(move |style| style.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .on_click(move |_, _, cx| {
                    if let Some(rule) = row_rules.get(src_idx) {
                        copy_rule_to_clipboard(rule, &row_cmd, cx);
                    }
                })
                .child(
                    div()
                        .w(px(54.0))
                        .flex_none()
                        .font_family(mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(tokens.on_surface_variant)
                        .child(format!("#{rule_num}")),
                )
                .child(TonalPill::new(rule.kind.clone()).tone(TonalPillTone::Secondary))
                .child(
                    div().flex_1().min_w_0().child(
                        Text::body_small(if payload_is_empty {
                            SharedString::new_static("--")
                        } else {
                            SharedString::from(rule.payload.clone())
                        })
                        .emphasized(!payload_is_empty)
                        .font_family(mono_font.clone())
                        .truncate_to_container()
                        .color_override(if payload_is_empty {
                            tokens.on_surface_variant
                        } else {
                            tokens.on_surface
                        }),
                    ),
                )
                .child(TonalPill::new(rule.proxy.clone()).tone(target_tone))
                .child(
                    div()
                        .id(("activity-rule-actions", ix))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .when_some(locate_provider_btn, |el, btn| el.child(btn))
                        .when_some(jump_btn, |el, btn| el.child(btn))
                        .child(copy_btn),
                ),
        )
        .into_any_element()
}

/// Scoped floating `460px` right-hand side sheet displaying external rule providers
/// (`ActivitySlice::rule_providers`) in a [`SegmentedGroup`] with per-provider / bulk update
/// actions and [`MorphLoader`] progress feedback.
pub struct RuleProvidersSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    scroll: ScrollHandle,
    updating_all: bool,
    updating_providers: HashSet<String>,
    highlighted_provider: Option<String>,
    _store_sub: Subscription,
}

impl RuleProvidersSheet {
    /// Creates a new [`RuleProvidersSheet`] subscribed to `Activity`, `Runtime`, and `Settings`.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_highlight(store, commands, None, cx)
    }

    /// Creates a new [`RuleProvidersSheet`] optionally highlighting `highlighted_provider`.
    pub fn new_with_highlight(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        highlighted_provider: Option<String>,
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
        let highlighted_provider = highlighted_provider
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        Self {
            store,
            commands,
            scroll: ScrollHandle::new(),
            updating_all: false,
            updating_providers: HashSet::new(),
            highlighted_provider,
            _store_sub: store_sub,
        }
    }

    /// Returns the rule provider name currently highlighted in this sheet, if any.
    pub fn highlighted_provider(&self) -> Option<&str> {
        self.highlighted_provider.as_deref()
    }

    /// Dispatches an update for all external rule providers and emits an info toast.
    pub fn update_all_providers(&self) {
        dispatch_update_all_rule_providers(&self.commands);
    }

    /// Dispatches an update for a single external rule provider and emits an info toast.
    pub fn update_provider(&self, name: impl Into<String>) {
        dispatch_update_rule_provider(&self.commands, name.into());
    }

    fn trigger_update_all(&mut self, cx: &mut Context<Self>) {
        if self.updating_all {
            return;
        }
        self.updating_all = true;
        self.commands
            .notify_info(rust_i18n::t!("activity.rules.providers_updating_all_toast").into_owned());
        cx.notify();

        let bus = self.commands.bus().clone();
        let commands = self.commands.clone();
        let join = self
            .commands
            .tokio_handle()
            .spawn(async move { bus.update_all_providers(ProviderKind::Rule).await });
        cx.spawn(async move |this, cx| {
            match join.await {
                Ok(Ok(report)) => {
                    if report.failed.is_empty() {
                        commands.notify_info(
                            rust_i18n::t!(
                                "activity.rules.providers_updated_all_toast",
                                updated = report.updated
                            )
                            .into_owned(),
                        );
                    } else {
                        commands.notify_error(
                            rust_i18n::t!(
                                "activity.rules.providers_updated_partial_toast",
                                updated = report.updated,
                                failed = report.failed.len()
                            )
                            .into_owned(),
                        );
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        command = "update_all_providers",
                        error = %err,
                        "coordinator command failed"
                    );
                    commands.notify_core_error(&err);
                }
                Err(join_err) => {
                    tracing::error!(
                        command = "update_all_providers",
                        is_panic = join_err.is_panic(),
                        error = %join_err,
                        "coordinator command task failed"
                    );
                    commands.notify_core_error(&CoreError::ChannelClosed);
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.updating_all = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn trigger_update_provider(&mut self, name: String, cx: &mut Context<Self>) {
        if self.updating_all || !self.updating_providers.insert(name.clone()) {
            return;
        }
        self.commands.notify_info(
            rust_i18n::t!(
                "activity.rules.providers_updating_toast",
                name = name.as_str()
            )
            .into_owned(),
        );
        cx.notify();

        let bus = self.commands.bus().clone();
        let commands = self.commands.clone();
        let provider_name = name.clone();
        let join = self
            .commands
            .tokio_handle()
            .spawn(async move { bus.update_provider(ProviderKind::Rule, provider_name).await });
        cx.spawn(async move |this, cx| {
            match join.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        command = "update_provider",
                        error = %err,
                        "coordinator command failed"
                    );
                    commands.notify_core_error(&err);
                }
                Err(join_err) => {
                    tracing::error!(
                        command = "update_provider",
                        is_panic = join_err.is_panic(),
                        error = %join_err,
                        "coordinator command task failed"
                    );
                    commands.notify_core_error(&CoreError::ChannelClosed);
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.updating_providers.remove(&name);
                cx.notify();
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_provider_row(
        &self,
        idx: usize,
        provider: &RuleProviderInfo,
        update_state: Option<&RuleProviderUpdateState>,
        batch_active: bool,
        now_unix_secs: i64,
        kernel_running: bool,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> SegmentedRow {
        let name = provider.name.clone();
        let is_highlighted = self
            .highlighted_provider
            .as_deref()
            .is_some_and(|target| target == name);
        let is_updating = matches!(update_state, Some(RuleProviderUpdateState::Updating))
            || self.updating_providers.contains(&name)
            || (self.updating_all && !batch_active && update_state.is_none());
        let failed_message = match update_state {
            Some(RuleProviderUpdateState::Failed { message }) => Some(message.as_str()),
            _ => None,
        };
        let update_tooltip = rust_i18n::t!(
            "activity.rules.providers_update_tooltip",
            name = name.as_str()
        )
        .into_owned();

        let trailing_control: AnyElement = if is_updating {
            div()
                .flex_none()
                .size(px(32.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    MorphLoader::new(
                        SharedString::from(format!("rule-provider-loading-{idx}")),
                        update_tooltip,
                    )
                    .size(px(18.0))
                    .color(tokens.primary),
                )
                .into_any_element()
        } else {
            let weak = cx.weak_entity();
            let update_name = name.clone();
            let btn = IconButton::new(
                SharedString::from(format!("rule-provider-update-{idx}")),
                update_tooltip.clone(),
                symbol_icon(Symbol::REFRESH),
            )
            .size(ControlSize::Small)
            .variant(IconButtonVariant::FilledTonal)
            .disabled(!kernel_running)
            .on_activate(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.trigger_update_provider(update_name.clone(), cx);
                });
            });
            Tooltip::plain(
                SharedString::from(format!("rule-provider-update-{idx}-tip")),
                btn,
                update_tooltip,
            )
            .into_any_element()
        };

        let mut name_wrap = div().flex_1().min_w_0().child(
            Text::title_small(name)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        );
        if is_highlighted {
            let marker = div().id("rule-provider-highlighted").child(name_wrap);
            #[cfg(any(test, feature = "test-support"))]
            let marker = {
                use gpui_base::TestSupportExt as _;
                marker.test_support()
            };
            name_wrap = div().flex_1().min_w_0().child(marker);
        }

        let top_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(name_wrap)
            .child(trailing_control);

        let mut pills_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(TonalPill::new(provider.behavior.clone()).tone(TonalPillTone::Primary))
            .child(TonalPill::new(provider.vehicle_type.clone()).tone(TonalPillTone::Secondary))
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "activity.rules.providers_rule_count",
                        count = provider.rule_count
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Neutral),
            );
        if let Some(error_msg) = failed_message {
            let err_pill = div()
                .id(SharedString::from(format!("rule-provider-error-{idx}")))
                .child(
                    TonalPill::new(
                        rust_i18n::t!("activity.rules.providers_failed_badge").into_owned(),
                    )
                    .tone(TonalPillTone::Error),
                );
            #[cfg(any(test, feature = "test-support"))]
            let err_pill = {
                use gpui_base::TestSupportExt as _;
                err_pill.test_support()
            };
            pills_row = pills_row.child(Tooltip::plain(
                SharedString::from(format!("rule-provider-error-{idx}-tip")),
                err_pill,
                error_msg.to_owned(),
            ));
        }

        let updated_at_el: Option<AnyElement> = provider
            .updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                if let Some(unix_secs) = parse_rfc3339_unix_secs(raw) {
                    let labels = match current_locale() {
                        AppLocale::ZhCn => RelativeTimeLabels::ZH,
                        AppLocale::EnUs => RelativeTimeLabels::EN,
                    };
                    let relative = format_relative_time(unix_secs, now_unix_secs, labels);
                    let display = rust_i18n::t!(
                        "activity.rules.providers_updated_at",
                        time = relative.as_str()
                    )
                    .into_owned();
                    let full_time = format_unix_datetime(unix_secs);
                    Tooltip::plain(
                        SharedString::from(format!("rule-provider-updated-{idx}-tip")),
                        div()
                            .id(SharedString::from(format!("rule-provider-updated-{idx}")))
                            .child(Text::label_medium(display).color(ColorRole::OnSurfaceVariant)),
                        full_time,
                    )
                    .into_any_element()
                } else {
                    Text::label_medium(
                        rust_i18n::t!("activity.rules.providers_updated_at", time = raw)
                            .into_owned(),
                    )
                    .color(ColorRole::OnSurfaceVariant)
                    .into_any_element()
                }
            });

        SegmentedRow::new()
            .id(SharedString::from(format!("rule-provider-card-{idx}")))
            .selected(is_highlighted)
            .padding_x(px(18.0))
            .padding_y(px(14.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(top_row)
                    .child(pills_row)
                    .when_some(updated_at_el, |col, el| col.child(el)),
            )
    }
}

impl Render for RuleProvidersSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let (kernel_running, activity) = {
            let store = self.store.read(cx);
            (store.runtime().kernel_running, store.activity().clone())
        };
        let providers = &activity.rule_providers;
        let batch_progress = activity.rule_provider_batch;
        let is_updating_all = self.updating_all || batch_progress.is_some();
        let now_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        let weak_all = cx.weak_entity();
        let update_all_btn = Button::new(
            "rule-providers-update-all",
            rust_i18n::t!("activity.rules.providers_update_all").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(if is_updating_all {
            MorphLoader::new(
                "rule-providers-updating-all-loader",
                rust_i18n::t!("activity.rules.providers_update_all").into_owned(),
            )
            .size(px(16.0))
            .color(tokens.on_secondary_container)
            .into_any_element()
        } else {
            symbol_icon(Symbol::REFRESH).into_any_element()
        })
        .disabled(providers.is_empty() || !kernel_running || is_updating_all)
        .on_activate(move |_, cx| {
            let _ = weak_all.update(cx, |this, cx| {
                this.trigger_update_all(cx);
            });
        });

        let mut header_left = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                TonalPill::new(
                    rust_i18n::t!("activity.rules.providers_count", count = providers.len())
                        .into_owned(),
                )
                .tone(TonalPillTone::Secondary),
            );
        if let Some(progress) = batch_progress {
            let progress_pill = div().id("rule-providers-batch-progress").child(
                TonalPill::new(
                    rust_i18n::t!(
                        "activity.rules.providers_progress",
                        completed = progress.completed,
                        total = progress.total
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Primary),
            );
            #[cfg(any(test, feature = "test-support"))]
            let progress_pill = {
                use gpui_base::TestSupportExt as _;
                progress_pill.test_support()
            };
            header_left = header_left.child(progress_pill);
        }

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(header_left)
            .child(update_all_btn);

        let mut body = SheetBody::new();

        if providers.is_empty() {
            body = body.child(
                EmptyCanvas::new(rust_i18n::t!("activity.rules.providers_empty").into_owned())
                    .icon(symbol_icon(Symbol::CLOUD_DOWNLOAD).size(px(28.0))),
            );
        } else {
            let mut group = SegmentedGroup::new();
            for (idx, provider) in providers.iter().enumerate() {
                group = group.row(self.render_provider_row(
                    idx,
                    provider,
                    activity.rule_provider_updates.get(&provider.name),
                    batch_progress.is_some(),
                    now_unix_secs,
                    kernel_running,
                    &tokens,
                    cx,
                ));
            }
            body = body.child(group);
        }

        div()
            .id("rule-providers-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().flex_none().w_full().pt(px(4.0)).child(header))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("rule-providers-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical(
                        "rule-providers-scrollbar",
                        &self.scroll,
                    )),
            )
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

        let by_target = filter_rules_with_target(&rules, "", Some("DIRECT"));
        assert_eq!(by_target.len(), 1);
        assert_eq!(by_target[0].0, 2);

        let by_target_and_query = filter_rules_with_target(&rules, "github", Some("Proxy"));
        assert_eq!(by_target_and_query.len(), 1);
        assert_eq!(by_target_and_query[0].0, 1);

        let mismatched = filter_rules_with_target(&rules, "github", Some("DIRECT"));
        assert!(mismatched.is_empty());
    }

    #[test]
    fn collect_rule_target_buckets_orders_by_frequency_then_name() {
        let rules = vec![
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "a.com".into(),
                proxy: "Proxy".into(),
            },
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "b.com".into(),
                proxy: "DIRECT".into(),
            },
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "c.com".into(),
                proxy: "Proxy".into(),
            },
            RuleEntry {
                kind: "DOMAIN-SUFFIX".into(),
                payload: "d.com".into(),
                proxy: "Streaming".into(),
            },
        ];

        assert_eq!(
            collect_rule_target_buckets(&rules, 10),
            vec![
                ("Proxy".to_owned(), 2),
                ("DIRECT".to_owned(), 1),
                ("Streaming".to_owned(), 1),
            ]
        );
        assert_eq!(
            collect_rule_target_buckets(&rules, 2),
            vec![("Proxy".to_owned(), 2), ("DIRECT".to_owned(), 1)]
        );
    }
}
