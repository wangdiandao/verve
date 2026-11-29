//! Connections tab: virtualized live connections table, protocol/keyword filtering,
//! column sorting, pause-snapshot freeze, detail side sheet, and quick-rule side sheet.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, Subscription, UniformListScrollHandle, WeakEntity, Window, div, prelude::FluentBuilder,
    px, uniform_list,
};
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, Chip, ControlSize,
    Divider, IconButton, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::kernel::ConnectionInfo;
use verve_ui_kit::{
    EmptyState, ThemeTokens, format_bytes, format_elapsed_compact, format_throughput_bps,
    format_unix_time_hms_ms, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle, SideSheetSpec};

use super::{ActivityView, mono_font_family};

const CONNECTION_ROW_HEIGHT_PX: f32 = 40.0;
const DETAIL_SHEET_WIDTH_PX: f32 = 440.0;
const QUICK_RULE_SHEET_WIDTH_PX: f32 = 420.0;

/// Common two-label public suffixes used to avoid collapsing domains like `api.example.co.uk`
/// into `co.uk`.
const COMPOUND_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
    "com.hk", "com.tw", "org.tw", "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp",
    "com.sg", "co.kr", "com.br", "co.in",
];

/// Transport protocol filter applied to active connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolFilter {
    /// Include all transport protocols.
    #[default]
    All,
    /// Include only TCP connections (`network == "tcp"`, case-insensitive).
    Tcp,
    /// Include only UDP connections (`network == "udp"`, case-insensitive).
    Udp,
}

impl ProtocolFilter {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }

    /// Parses a [`ProtocolFilter`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "tcp" => Self::Tcp,
            "udp" => Self::Udp,
            _ => Self::All,
        }
    }

    /// Returns `true` when `network` matches this filter.
    pub fn matches(self, network: &str) -> bool {
        match self {
            Self::All => true,
            Self::Tcp => network.eq_ignore_ascii_case("tcp"),
            Self::Udp => network.eq_ignore_ascii_case("udp"),
        }
    }
}

/// Sortable column in the live connections table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionSortColumn {
    /// Sort by effective display host (alphabetical, case-insensitive).
    Host,
    /// Sort by aggregate instantaneous throughput (`download_bps + upload_bps`).
    #[default]
    Rate,
    /// Sort by cumulative traffic (`download_bytes + upload_bytes`).
    Total,
    /// Sort by elapsed connection duration.
    Duration,
}

impl ConnectionSortColumn {
    /// Returns the default sort direction when first activating this column.
    pub const fn default_direction(self) -> SortDirection {
        match self {
            Self::Host => SortDirection::Ascending,
            Self::Rate | Self::Total | Self::Duration => SortDirection::Descending,
        }
    }
}

/// Ordering direction for sortable table columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    /// Smallest / lexicographically earliest values first.
    Ascending,
    /// Largest / lexicographically latest values first.
    #[default]
    Descending,
}

impl SortDirection {
    /// Flips between [`SortDirection::Ascending`] and [`SortDirection::Descending`].
    pub const fn toggled(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Pre-computed declarative quick-rule match candidate derived from a [`ConnectionInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickRuleCandidate {
    /// Mihomo rule matcher keyword (e.g. `"DOMAIN"`, `"DOMAIN-SUFFIX"`, `"PROCESS-NAME"`, `"IP-CIDR"`).
    pub kind: String,
    /// Matcher payload (e.g. `"api.github.com"`, `"github.com"`, `"chrome.exe"`, `"1.1.1.1/32"`).
    pub payload: String,
}

impl QuickRuleCandidate {
    /// Formats this candidate into a complete Mihomo rule line targeting `policy`.
    pub fn format_rule(&self, policy: &str) -> String {
        format!("{},{},{}", self.kind, self.payload, policy.trim())
    }
}

/// Returns the current wall-clock Unix epoch timestamp in milliseconds.
pub(crate) fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Returns the preferred human-readable host label for `conn` (`sniff_host` -> `host` -> `destination_ip`).
pub(crate) fn effective_host(conn: &ConnectionInfo) -> &str {
    let sniff = conn.sniff_host.trim();
    if !sniff.is_empty() {
        return sniff;
    }
    let host = conn.host.trim();
    if !host.is_empty() {
        return host;
    }
    conn.destination_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("--")
}

/// Returns the elapsed connection duration in whole seconds relative to `now_unix_ms`.
pub(crate) fn connection_elapsed_secs(conn: &ConnectionInfo, now_unix_ms: u64) -> u64 {
    if conn.start_unix_ms == 0 {
        return 0;
    }
    now_unix_ms.saturating_sub(conn.start_unix_ms) / 1_000
}

fn format_matched_rule(conn: &ConnectionInfo) -> String {
    let kind = conn.rule.trim();
    let payload = conn.rule_payload.trim();
    match (kind.is_empty(), payload.is_empty()) {
        (true, true) => "--".to_owned(),
        (false, true) => kind.to_owned(),
        (true, false) => payload.to_owned(),
        (false, false) => format!("{kind} ({payload})"),
    }
}

fn parse_ip_candidate(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    trimmed.parse::<IpAddr>().ok()
}

/// Extracts a registrable/parent domain suffix from `host` (e.g. `"api.github.com"` -> `"github.com"`).
///
/// Returns `None` for empty strings, raw IP addresses, single-label hostnames, or invalid inputs.
pub fn extract_domain_suffix(host: &str) -> Option<String> {
    let cleaned = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if cleaned.is_empty()
        || cleaned.contains(char::is_whitespace)
        || cleaned.contains(',')
        || parse_ip_candidate(&cleaned).is_some()
    {
        return None;
    }

    let labels: Vec<&str> = cleaned.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
        return None;
    }

    if labels.len() == 2 {
        return Some(cleaned);
    }

    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if COMPOUND_PUBLIC_SUFFIXES.contains(&last_two.as_str()) {
        if labels.len() >= 3 {
            return Some(format!("{}.{last_two}", labels[labels.len() - 3]));
        }
        return Some(cleaned);
    }

    Some(last_two)
}

/// Pre-computes ordered declarative quick-rule candidates (`DOMAIN`, `DOMAIN-SUFFIX`,
/// `PROCESS-NAME`, and `IP-CIDR`) from `conn`.
pub fn build_quick_rule_candidates(conn: &ConnectionInfo) -> Vec<QuickRuleCandidate> {
    let mut candidates = Vec::new();
    let mut push_unique = |kind: &str, payload: String| {
        if payload.is_empty() || payload.contains(',') || payload.contains(['\r', '\n']) {
            return;
        }
        let exists = candidates.iter().any(|c: &QuickRuleCandidate| {
            c.kind.eq_ignore_ascii_case(kind) && c.payload.eq_ignore_ascii_case(&payload)
        });
        if !exists {
            candidates.push(QuickRuleCandidate {
                kind: kind.to_owned(),
                payload,
            });
        }
    };

    let primary_host = if !conn.sniff_host.trim().is_empty() {
        conn.sniff_host.trim()
    } else {
        conn.host.trim()
    };

    if !primary_host.is_empty()
        && !primary_host.contains(char::is_whitespace)
        && parse_ip_candidate(primary_host).is_none()
    {
        let normalized_host = primary_host.trim_end_matches('.').to_ascii_lowercase();
        push_unique("DOMAIN", normalized_host.clone());
        if let Some(suffix) = extract_domain_suffix(&normalized_host) {
            push_unique("DOMAIN-SUFFIX", suffix);
        }
    }

    let process = conn.process.trim();
    if !process.is_empty() {
        push_unique("PROCESS-NAME", process.to_owned());
    }

    let dest_ip = conn
        .destination_ip
        .as_deref()
        .and_then(parse_ip_candidate)
        .or_else(|| parse_ip_candidate(primary_host));
    if let Some(ip) = dest_ip {
        let cidr = match ip {
            IpAddr::V4(v4) => format!("{v4}/32"),
            IpAddr::V6(v6) => format!("{v6}/128"),
        };
        push_unique("IP-CIDR", cidr);
    }

    candidates
}

/// Filters `connections` by protocol and case-insensitive substring query, then sorts by
/// `(sort_column, sort_direction)` with deterministic tie-breaking by connection `id`.
pub fn filter_and_sort_connections(
    connections: &[ConnectionInfo],
    query: &str,
    protocol: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    now_unix_ms: u64,
) -> Vec<ConnectionInfo> {
    let needle = query.trim().to_lowercase();

    let mut filtered: Vec<ConnectionInfo> = connections
        .iter()
        .filter(|conn| {
            if !protocol.matches(&conn.network) {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            conn.host.to_lowercase().contains(&needle)
                || conn.sniff_host.to_lowercase().contains(&needle)
                || conn
                    .destination_ip
                    .as_deref()
                    .is_some_and(|ip| ip.to_lowercase().contains(&needle))
                || conn.process.to_lowercase().contains(&needle)
                || conn.rule.to_lowercase().contains(&needle)
                || conn.rule_payload.to_lowercase().contains(&needle)
                || conn
                    .chains
                    .iter()
                    .any(|c| c.to_lowercase().contains(&needle))
        })
        .cloned()
        .collect();

    filtered.sort_by(|a, b| {
        let ord = match sort_column {
            ConnectionSortColumn::Host => effective_host(a)
                .to_lowercase()
                .cmp(&effective_host(b).to_lowercase()),
            ConnectionSortColumn::Rate => {
                let rate_a = a.download_bps.saturating_add(a.upload_bps);
                let rate_b = b.download_bps.saturating_add(b.upload_bps);
                rate_a.cmp(&rate_b)
            }
            ConnectionSortColumn::Total => {
                let total_a = a.download_bytes.saturating_add(a.upload_bytes);
                let total_b = b.download_bytes.saturating_add(b.upload_bytes);
                total_a.cmp(&total_b)
            }
            ConnectionSortColumn::Duration => {
                let dur_a = now_unix_ms.saturating_sub(a.start_unix_ms);
                let dur_b = now_unix_ms.saturating_sub(b.start_unix_ms);
                dur_a.cmp(&dur_b)
            }
        };

        let directed = match sort_direction {
            SortDirection::Ascending => ord,
            SortDirection::Descending => ord.reverse(),
        };

        directed.then_with(|| a.id.cmp(&b.id))
    });

    filtered
}

/// Scoped UI state owned by [`ActivityView`] for the Connections tab.
pub(crate) struct ConnectionsTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    protocol_filter: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    paused_snapshot: Option<Vec<ConnectionInfo>>,
    list_scroll: UniformListScrollHandle,
}

impl ConnectionsTabState {
    pub(crate) fn new() -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            protocol_filter: ProtocolFilter::All,
            sort_column: ConnectionSortColumn::Rate,
            sort_direction: SortDirection::Descending,
            paused_snapshot: None,
            list_scroll: UniformListScrollHandle::new(),
        }
    }

    pub(crate) fn query(&self) -> &str {
        &self.search_query
    }

    pub(crate) fn protocol_filter(&self) -> ProtocolFilter {
        self.protocol_filter
    }

    pub(crate) fn sort(&self) -> (ConnectionSortColumn, SortDirection) {
        (self.sort_column, self.sort_direction)
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_snapshot.is_some()
    }

    pub(crate) fn set_protocol_filter(&mut self, filter: ProtocolFilter) {
        self.protocol_filter = filter;
    }

    pub(crate) fn toggle_sort(&mut self, column: ConnectionSortColumn) {
        if self.sort_column == column {
            self.sort_direction = self.sort_direction.toggled();
        } else {
            self.sort_column = column;
            self.sort_direction = column.default_direction();
        }
    }

    pub(crate) fn toggle_pause(&mut self, live_connections: &[ConnectionInfo]) {
        if self.paused_snapshot.is_some() {
            self.paused_snapshot = None;
        } else {
            self.paused_snapshot = Some(live_connections.to_vec());
        }
    }

    pub(crate) fn source_connections<'a>(
        &'a self,
        live_connections: &'a [ConnectionInfo],
    ) -> &'a [ConnectionInfo] {
        self.paused_snapshot.as_deref().unwrap_or(live_connections)
    }

    pub(crate) fn visible_connections(
        &self,
        live_connections: &[ConnectionInfo],
        now_unix_ms: u64,
    ) -> Vec<ConnectionInfo> {
        let source = self.source_connections(live_connections);
        filter_and_sort_connections(
            source,
            &self.search_query,
            self.protocol_filter,
            self.sort_column,
            self.sort_direction,
            now_unix_ms,
        )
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
        let desired_placeholder =
            rust_i18n::t!("activity.connections.search_placeholder").into_owned();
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
                if this.connections_state.search_query != next {
                    this.connections_state.search_query = next;
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }
}

/// Opens the scoped [`ConnectionDetailSheet`] (`440px`) in `shell`.
pub(crate) fn open_connection_detail_sheet(
    conn: ConnectionInfo,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ConnectionDetailSheet> {
    let title = rust_i18n::t!("activity.connections.detail_title").into_owned();
    let sheet_shell = shell.clone();
    let sheet = cx.new(|_| ConnectionDetailSheet::new(conn, store, commands, sheet_shell));
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into()).width(px(DETAIL_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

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

/// Opens a destructive confirmation dialog to close all active connections.
pub(crate) fn open_close_all_confirm(
    commands: CommandDispatcher,
    shell: &ShellHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let spec = ConfirmDialogSpec::new(
        rust_i18n::t!("activity.connections.close_all_confirm_title").into_owned(),
        rust_i18n::t!("activity.connections.close_all_confirm_desc").into_owned(),
        rust_i18n::t!("activity.connections.close_all_confirm_btn").into_owned(),
        move |_, _| {
            commands.close_connection(None);
        },
    )
    .destructive(true);
    shell.open_confirm(spec, window, cx);
}

/// Renders the full Connections tab (toolbar, live summary, sortable header, virtualized table).
pub(crate) fn render_connections_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> AnyElement {
    let search_state = view.connections_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let live_connections = view.store.read(cx).activity().connections.clone();
    let total_count = view
        .connections_state
        .source_connections(&live_connections)
        .len();
    let now_unix_ms = current_unix_ms();
    let visible = Arc::new(
        view.connections_state
            .visible_connections(&live_connections, now_unix_ms),
    );
    let visible_count = visible.len();

    let total_down_bps: u64 = visible.iter().map(|c| c.download_bps).sum();
    let total_up_bps: u64 = visible.iter().map(|c| c.upload_bps).sum();
    let is_paused = view.connections_state.is_paused();
    let protocol_filter = view.connections_state.protocol_filter();
    let (sort_col, sort_dir) = view.connections_state.sort();

    // 1. Toolbar
    let search_field = div().flex_1().min_w(px(200.0)).max_w(px(380.0)).child(
        TextField::outlined(
            "activity-connections-search",
            rust_i18n::t!("activity.connections.search_label").into_owned(),
            &search_state,
        )
        .show_label(false)
        .leading(symbol_icon(Symbol::SEARCH))
        .clearable(true)
        .clear_label(rust_i18n::t!("activity.connections.clear_search").into_owned())
        .min_height(px(40.0)),
    );

    let proto_view = cx.weak_entity();
    let protocol_group = ButtonGroup::connected(
        "activity-connections-protocol",
        rust_i18n::t!("activity.connections.protocol_label").into_owned(),
        [
            ButtonGroupItem::new(
                "all",
                rust_i18n::t!("activity.connections.protocol_all").into_owned(),
            ),
            ButtonGroupItem::new(
                "tcp",
                rust_i18n::t!("activity.connections.protocol_tcp").into_owned(),
            ),
            ButtonGroupItem::new(
                "udp",
                rust_i18n::t!("activity.connections.protocol_udp").into_owned(),
            ),
        ],
    )
    .selection(
        ButtonGroupSelection::SingleRequired,
        [protocol_filter.id_str().into()],
    )
    .on_change(move |selected, _, cx| {
        if let Some(first) = selected.first() {
            let next = ProtocolFilter::from_id_str(first.as_ref());
            let _ = proto_view.update(cx, |this, cx| {
                this.set_protocol_filter(next, cx);
            });
        }
    });

    let pause_view = cx.weak_entity();
    let pause_btn = Button::new(
        "activity-connections-pause",
        if is_paused {
            rust_i18n::t!("activity.resume").into_owned()
        } else {
            rust_i18n::t!("activity.pause").into_owned()
        },
    )
    .variant(if is_paused {
        ButtonVariant::FilledTonal
    } else {
        ButtonVariant::Outlined
    })
    .leading_icon(symbol_icon(if is_paused {
        Symbol::PLAY_ARROW
    } else {
        Symbol::PAUSE
    }))
    .on_activate(move |_, cx| {
        let _ = pause_view.update(cx, |this, cx| {
            this.toggle_connections_pause(cx);
        });
    });

    let close_all_view = cx.weak_entity();
    let close_all_btn = Button::new(
        "activity-connections-close-all",
        rust_i18n::t!("activity.connections.close_all").into_owned(),
    )
    .variant(ButtonVariant::Outlined)
    .leading_icon(symbol_icon(Symbol::DELETE_SWEEP))
    .disabled(live_connections.is_empty())
    .on_activate(move |window, cx| {
        let _ = close_all_view.update(cx, |this, cx| {
            this.confirm_close_all_connections(window, cx);
        });
    });

    let toolbar = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(search_field)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(protocol_group)
                .child(pause_btn)
                .child(close_all_btn),
        );

    // 2. Live summary row
    let summary_count = if visible_count == total_count {
        rust_i18n::t!("activity.connections.summary_total", count = total_count).into_owned()
    } else {
        rust_i18n::t!(
            "activity.connections.summary_filtered",
            visible = visible_count,
            total = total_count
        )
        .into_owned()
    };

    let summary_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface_variant)
                        .child(summary_count),
                )
                .when(is_paused, |row| {
                    row.child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.warning_container)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_warning_container)
                            .child(rust_i18n::t!("activity.paused_badge").into_owned()),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(format!("↓ {}", format_throughput_bps(total_down_bps)))
                .child(format!("↑ {}", format_throughput_bps(total_up_bps))),
        );

    // 3. Table container with sortable header + virtualized body
    let header_row = render_table_header(sort_col, sort_dir, tokens, cx.weak_entity());

    let table_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(
                rust_i18n::t!("activity.connections.empty_title").into_owned(),
                "",
            ))
            .into_any_element()
    } else if visible.is_empty() {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(
                rust_i18n::t!("activity.connections.search_empty_title").into_owned(),
                "",
            ))
            .into_any_element()
    } else {
        let items = Arc::clone(&visible);
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_store = view.store.clone();
        let row_commands = view.commands.clone();
        let row_shell = view.shell.clone();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                uniform_list(
                    "activity-connections-list",
                    items.len(),
                    move |range, _window, _cx| {
                        range
                            .map(|ix| {
                                let conn = &items[ix];
                                render_connection_row(
                                    ix,
                                    conn,
                                    now_unix_ms,
                                    &row_tokens,
                                    &row_mono,
                                    &row_store,
                                    &row_commands,
                                    &row_shell,
                                )
                            })
                            .collect::<Vec<AnyElement>>()
                    },
                )
                .track_scroll(&view.connections_state.list_scroll)
                .size_full(),
            )
            .into_any_element()
    };

    let table_card = div()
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
        .child(header_row)
        .child(table_body);

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(toolbar)
        .child(summary_row)
        .child(table_card)
        .into_any_element()
}

fn render_sort_header_cell(
    id: &'static str,
    label: String,
    column: ConnectionSortColumn,
    active_col: ConnectionSortColumn,
    active_dir: SortDirection,
    tokens: &ThemeTokens,
    view: WeakEntity<ActivityView>,
) -> gpui::Stateful<gpui::Div> {
    let is_active = active_col == column;
    let chevron = if is_active {
        Some(match active_dir {
            SortDirection::Ascending => Symbol::KEYBOARD_ARROW_UP,
            SortDirection::Descending => Symbol::KEYBOARD_ARROW_DOWN,
        })
    } else {
        None
    };

    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .text_xs()
        .font_weight(if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if is_active {
            tokens.primary
        } else {
            tokens.on_surface_variant
        })
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.toggle_connection_sort(column, cx);
            });
        })
        .child(label)
        .when_some(chevron, |el, sym| el.child(symbol_icon(sym).size(px(14.0))))
}

fn render_table_header(
    active_col: ConnectionSortColumn,
    active_dir: SortDirection,
    tokens: &ThemeTokens,
    view: WeakEntity<ActivityView>,
) -> AnyElement {
    div()
        .w_full()
        .h(px(36.0))
        .px(px(12.0))
        .rounded_t(px(12.0))
        .bg(tokens.surface_container)
        .border_b_1()
        .border_color(tokens.outline_variant)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            render_sort_header_cell(
                "activity-sort-host",
                rust_i18n::t!("activity.connections.col_host").into_owned(),
                ConnectionSortColumn::Host,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .flex_1()
            .min_w(px(160.0)),
        )
        .child(
            div()
                .w(px(130.0))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("activity.connections.col_chain").into_owned()),
        )
        .child(
            div()
                .w(px(140.0))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("activity.connections.col_rule").into_owned()),
        )
        .child(
            div()
                .w(px(110.0))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("activity.connections.col_process").into_owned()),
        )
        .child(
            render_sort_header_cell(
                "activity-sort-rate",
                rust_i18n::t!("activity.connections.col_rate").into_owned(),
                ConnectionSortColumn::Rate,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .w(px(125.0))
            .flex_none(),
        )
        .child(
            render_sort_header_cell(
                "activity-sort-total",
                rust_i18n::t!("activity.connections.col_total").into_owned(),
                ConnectionSortColumn::Total,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .w(px(115.0))
            .flex_none(),
        )
        .child(
            render_sort_header_cell(
                "activity-sort-duration",
                rust_i18n::t!("activity.connections.col_duration").into_owned(),
                ConnectionSortColumn::Duration,
                active_col,
                active_dir,
                tokens,
                view,
            )
            .w(px(76.0))
            .flex_none(),
        )
        .child(
            div()
                .w(px(72.0))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("activity.connections.col_actions").into_owned()),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_connection_row(
    ix: usize,
    conn: &ConnectionInfo,
    now_unix_ms: u64,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    store: &Entity<UiStore>,
    commands: &CommandDispatcher,
    shell: &ShellHandle,
) -> AnyElement {
    let host_label = effective_host(conn).to_owned();
    let proto_label = conn.network.to_ascii_uppercase();
    let chain_label = if conn.chains.is_empty() {
        "--".to_owned()
    } else {
        conn.chains.join(" → ")
    };
    let rule_label = format_matched_rule(conn);
    let process_label = if conn.process.trim().is_empty() {
        "--".to_owned()
    } else {
        conn.process.clone()
    };
    let rate_label = format!(
        "↓{} / ↑{}",
        format_throughput_bps(conn.download_bps),
        format_throughput_bps(conn.upload_bps)
    );
    let total_label = format_bytes(conn.download_bytes.saturating_add(conn.upload_bytes));
    let duration_label = format_elapsed_compact(connection_elapsed_secs(conn, now_unix_ms));

    // Primary click -> ConnectionDetailSheet
    let detail_conn = conn.clone();
    let detail_store = store.clone();
    let detail_commands = commands.clone();
    let detail_shell = shell.clone();

    // Right click -> QuickRuleSheet
    let rclick_conn = conn.clone();
    let rclick_store = store.clone();
    let rclick_commands = commands.clone();
    let rclick_shell = shell.clone();

    // Quick-rule button -> QuickRuleSheet
    let qr_conn = conn.clone();
    let qr_store = store.clone();
    let qr_commands = commands.clone();
    let qr_shell = shell.clone();
    let quick_rule_btn = IconButton::new(
        SharedString::from(format!("activity-conn-quick-rule-{ix}")),
        rust_i18n::t!("activity.connections.quick_rule_tooltip").into_owned(),
        symbol_icon(Symbol::ADD_CIRCLE),
    )
    .size(ControlSize::ExtraSmall)
    .on_activate(move |window, cx| {
        let _ = open_quick_rule_sheet(
            qr_conn.clone(),
            qr_store.clone(),
            qr_commands.clone(),
            qr_shell.clone(),
            window,
            cx,
        );
    });

    // Close connection button
    let close_id = conn.id.clone();
    let close_commands = commands.clone();
    let close_btn = IconButton::new(
        SharedString::from(format!("activity-conn-close-{ix}")),
        rust_i18n::t!("activity.connections.close_tooltip").into_owned(),
        symbol_icon(Symbol::CLOSE),
    )
    .size(ControlSize::ExtraSmall)
    .on_activate(move |_, _| {
        close_commands.close_connection(Some(close_id.clone()));
    });

    let hover_bg = tokens.surface_container;

    div()
        .id(("activity-conn-row", ix))
        .w_full()
        .h(px(CONNECTION_ROW_HEIGHT_PX))
        .px(px(12.0))
        .border_b_1()
        .border_color(tokens.outline_variant)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .on_click(move |_, window, cx| {
            let _ = open_connection_detail_sheet(
                detail_conn.clone(),
                detail_store.clone(),
                detail_commands.clone(),
                detail_shell.clone(),
                window,
                cx,
            );
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            let _ = open_quick_rule_sheet(
                rclick_conn.clone(),
                rclick_store.clone(),
                rclick_commands.clone(),
                rclick_shell.clone(),
                window,
                cx,
            );
        })
        .child(
            div()
                .flex_1()
                .min_w(px(160.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(if conn.network.eq_ignore_ascii_case("udp") {
                            tokens.tertiary_container
                        } else {
                            tokens.secondary_container
                        })
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if conn.network.eq_ignore_ascii_case("udp") {
                            tokens.on_tertiary_container
                        } else {
                            tokens.on_secondary_container
                        })
                        .child(proto_label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface)
                        .child(host_label),
                ),
        )
        .child(
            div()
                .w(px(130.0))
                .flex_none()
                .truncate()
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(chain_label),
        )
        .child(
            div()
                .w(px(140.0))
                .flex_none()
                .truncate()
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(rule_label),
        )
        .child(
            div()
                .w(px(110.0))
                .flex_none()
                .truncate()
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(process_label),
        )
        .child(
            div()
                .w(px(125.0))
                .flex_none()
                .truncate()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface)
                .child(rate_label),
        )
        .child(
            div()
                .w(px(115.0))
                .flex_none()
                .truncate()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(total_label),
        )
        .child(
            div()
                .w(px(76.0))
                .flex_none()
                .truncate()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(duration_label),
        )
        .child(
            div()
                .id(("activity-conn-actions", ix))
                .w(px(72.0))
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(2.0))
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(quick_rule_btn)
                .child(close_btn),
        )
        .into_any_element()
}

/// Scoped `440px` right-hand side sheet displaying full structured metadata for a connection.
pub struct ConnectionDetailSheet {
    connection: ConnectionInfo,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
}

impl ConnectionDetailSheet {
    /// Creates a new [`ConnectionDetailSheet`] inspecting `connection`.
    pub fn new(
        connection: ConnectionInfo,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
    ) -> Self {
        Self {
            connection,
            store,
            commands,
            shell,
            scroll: ScrollHandle::new(),
        }
    }

    /// Returns the inspected [`ConnectionInfo`].
    pub fn connection(&self) -> &ConnectionInfo {
        &self.connection
    }

    /// Transitions the active side sheet into [`QuickRuleSheet`] pre-filled from this connection.
    pub fn open_quick_rule(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickRuleSheet> {
        open_quick_rule_sheet(
            self.connection.clone(),
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        )
    }

    /// Dispatches `close_connection(Some(id))` and closes the side sheet.
    pub fn close_connection(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.commands
            .close_connection(Some(self.connection.id.clone()));
        self.shell.close_sheet(window, cx);
    }
}

fn detail_kv_row(
    label: String,
    value: String,
    mono: Option<&SharedString>,
    tokens: &ThemeTokens,
) -> AnyElement {
    let mut value_div = div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(tokens.on_surface);
    if let Some(font) = mono {
        value_div = value_div.font_family(font.clone());
    }

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(label),
        )
        .child(value_div.child(value))
        .into_any_element()
}

fn detail_section_card(title: String, tokens: &ThemeTokens) -> gpui::Div {
    div()
        .p(px(14.0))
        .rounded(px(14.0))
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
                .child(title),
        )
}

impl Render for ConnectionDetailSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let conn = &self.connection;
        let now_ms = current_unix_ms();

        let source_endpoint = match (
            conn.source_ip.trim().is_empty(),
            conn.source_port.trim().is_empty(),
        ) {
            (true, _) => "--".to_owned(),
            (false, true) => conn.source_ip.trim().to_owned(),
            (false, false) => format!("{}:{}", conn.source_ip.trim(), conn.source_port.trim()),
        };

        let dest_endpoint = match (
            conn.destination_ip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            conn.destination_port,
        ) {
            (Some(ip), Some(port)) => format!("{ip}:{port}"),
            (Some(ip), None) => ip.to_owned(),
            (None, Some(port)) => format!(":{port}"),
            (None, None) => "--".to_owned(),
        };

        let network_type = if conn.conn_type.trim().is_empty() {
            conn.network.to_ascii_uppercase()
        } else {
            format!("{} · {}", conn.network.to_ascii_uppercase(), conn.conn_type)
        };

        let mut identity_card = detail_section_card(
            rust_i18n::t!("activity.connections.detail_section_identity").into_owned(),
            &tokens,
        )
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_host").into_owned(),
            if conn.host.trim().is_empty() {
                "--".to_owned()
            } else {
                conn.host.clone()
            },
            Some(&mono_font),
            &tokens,
        ));

        if !conn.sniff_host.trim().is_empty() {
            identity_card = identity_card.child(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_sniff_host").into_owned(),
                conn.sniff_host.clone(),
                Some(&mono_font),
                &tokens,
            ));
        }

        identity_card = identity_card
            .child(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_network").into_owned(),
                network_type,
                None,
                &tokens,
            ))
            .child(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_source").into_owned(),
                source_endpoint,
                Some(&mono_font),
                &tokens,
            ))
            .child(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_destination").into_owned(),
                dest_endpoint,
                Some(&mono_font),
                &tokens,
            ));

        let mut chain_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.0));
        if conn.chains.is_empty() {
            chain_row = chain_row.child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child("--"),
            );
        } else {
            for (i, hop) in conn.chains.iter().enumerate() {
                if i > 0 {
                    chain_row = chain_row.child(
                        div()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child("→"),
                    );
                }
                chain_row = chain_row.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(tokens.secondary_container)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_secondary_container)
                        .child(hop.clone()),
                );
            }
        }

        let mut routing_card = detail_section_card(
            rust_i18n::t!("activity.connections.detail_section_routing").into_owned(),
            &tokens,
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(rust_i18n::t!("activity.connections.detail_chain").into_owned()),
                )
                .child(chain_row),
        )
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_rule").into_owned(),
            format_matched_rule(conn),
            Some(&mono_font),
            &tokens,
        ))
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_process").into_owned(),
            if conn.process.trim().is_empty() {
                "--".to_owned()
            } else {
                conn.process.clone()
            },
            None,
            &tokens,
        ));

        if !conn.process_path.trim().is_empty() {
            routing_card = routing_card.child(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_process_path").into_owned(),
                conn.process_path.clone(),
                Some(&mono_font),
                &tokens,
            ));
        }

        let traffic_card = detail_section_card(
            rust_i18n::t!("activity.connections.detail_section_traffic").into_owned(),
            &tokens,
        )
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_rate").into_owned(),
            format!(
                "↓ {} · ↑ {}",
                format_throughput_bps(conn.download_bps),
                format_throughput_bps(conn.upload_bps)
            ),
            Some(&mono_font),
            &tokens,
        ))
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_total").into_owned(),
            format!(
                "↓ {} · ↑ {}",
                format_bytes(conn.download_bytes),
                format_bytes(conn.upload_bytes)
            ),
            Some(&mono_font),
            &tokens,
        ))
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_started").into_owned(),
            format_unix_time_hms_ms(conn.start_unix_ms as i64),
            Some(&mono_font),
            &tokens,
        ))
        .child(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_duration").into_owned(),
            format_elapsed_compact(connection_elapsed_secs(conn, now_ms)),
            Some(&mono_font),
            &tokens,
        ));

        let weak_rule = cx.weak_entity();
        let add_rule_btn = Button::new(
            "activity-detail-add-quick-rule",
            rust_i18n::t!("activity.connections.detail_add_rule").into_owned(),
        )
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(symbol_icon(Symbol::ADD_CIRCLE))
        .on_activate(move |window, cx| {
            let _ = weak_rule.update(cx, |this, cx| {
                this.open_quick_rule(window, cx);
            });
        });

        let weak_close = cx.weak_entity();
        let close_btn = Button::new(
            "activity-detail-close-connection",
            rust_i18n::t!("activity.connections.detail_close").into_owned(),
        )
        .variant(ButtonVariant::Outlined)
        .leading_icon(symbol_icon(Symbol::CLOSE))
        .on_activate(move |window, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.close_connection(window, cx);
            });
        });

        div()
            .id("connection-detail-sheet")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("connection-detail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(identity_card)
                    .child(routing_card)
                    .child(traffic_card),
            )
            .child(Divider::horizontal())
            .child(
                div()
                    .p(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(close_btn)
                    .child(add_rule_btn),
            )
    }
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
    scroll: ScrollHandle,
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
            scroll: ScrollHandle::new(),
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
            candidates_section = candidates_section.child(EmptyState::new(
                rust_i18n::t!("activity.quick_rule.empty_candidates").into_owned(),
                "",
            ));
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
        .variant(ButtonVariant::Text)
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
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("quick-rule-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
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
            .child(Divider::horizontal())
            .child(
                div()
                    .p(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(cancel_btn)
                    .child(submit_btn),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn sample_conn(
        id: &str,
        host: &str,
        sniff_host: &str,
        dest_ip: Option<&str>,
        process: &str,
        network: &str,
        down_bps: u64,
        up_bps: u64,
        down_bytes: u64,
        up_bytes: u64,
        start_unix_ms: u64,
    ) -> ConnectionInfo {
        ConnectionInfo {
            id: id.into(),
            host: host.into(),
            destination_ip: dest_ip.map(str::to_owned),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "54321".into(),
            process: process.into(),
            process_path: String::new(),
            sniff_host: sniff_host.into(),
            network: network.into(),
            conn_type: "HTTP".into(),
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "github.com".into(),
            chains: vec!["Proxy".into(), "hk-01".into()],
            upload_bytes: up_bytes,
            download_bytes: down_bytes,
            upload_bps: up_bps,
            download_bps: down_bps,
            start_unix_ms,
        }
    }

    #[test]
    fn extract_domain_suffix_handles_standard_compound_and_ip_inputs() {
        assert_eq!(
            extract_domain_suffix("api.github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            extract_domain_suffix("a.b.c.example.org."),
            Some("example.org".into())
        );
        assert_eq!(
            extract_domain_suffix("github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            extract_domain_suffix("cdn.news.bbc.co.uk"),
            Some("bbc.co.uk".into())
        );
        assert_eq!(
            extract_domain_suffix("api.service.example.com.cn"),
            Some("example.com.cn".into())
        );
        assert_eq!(extract_domain_suffix("1.1.1.1"), None);
        assert_eq!(extract_domain_suffix("2606:4700:4700::1111"), None);
        assert_eq!(extract_domain_suffix("localhost"), None);
        assert_eq!(extract_domain_suffix(""), None);
    }

    #[test]
    fn build_quick_rule_candidates_prefers_sniff_host_and_handles_v4_v6_and_process() {
        let conn = sample_conn(
            "1",
            "140.82.121.4",
            "api.github.com",
            Some("140.82.121.4"),
            "chrome.exe",
            "tcp",
            100,
            50,
            1_000,
            500,
            1_000,
        );
        let candidates = build_quick_rule_candidates(&conn);
        assert_eq!(
            candidates,
            vec![
                QuickRuleCandidate {
                    kind: "DOMAIN".into(),
                    payload: "api.github.com".into(),
                },
                QuickRuleCandidate {
                    kind: "DOMAIN-SUFFIX".into(),
                    payload: "github.com".into(),
                },
                QuickRuleCandidate {
                    kind: "PROCESS-NAME".into(),
                    payload: "chrome.exe".into(),
                },
                QuickRuleCandidate {
                    kind: "IP-CIDR".into(),
                    payload: "140.82.121.4/32".into(),
                },
            ]
        );
        assert_eq!(
            candidates[1].format_rule("Proxy"),
            "DOMAIN-SUFFIX,github.com,Proxy"
        );

        // Raw IPv6 connection without domain or process produces only /128 IP-CIDR.
        let v6_conn = sample_conn(
            "2",
            "2606:4700:4700::1111",
            "",
            Some("2606:4700:4700::1111"),
            "",
            "udp",
            0,
            0,
            0,
            0,
            1_000,
        );
        assert_eq!(
            build_quick_rule_candidates(&v6_conn),
            vec![QuickRuleCandidate {
                kind: "IP-CIDR".into(),
                payload: "2606:4700:4700::1111/128".into(),
            }]
        );
    }

    #[test]
    fn filter_and_sort_connections_supports_protocol_keyword_and_all_columns() {
        let now = 100_000;
        let list = vec![
            sample_conn(
                "c1",
                "zeta.example.com",
                "",
                Some("1.1.1.1"),
                "curl",
                "tcp",
                500,
                100,
                10_000,
                2_000,
                90_000, // 10s
            ),
            sample_conn(
                "c2",
                "alpha.github.com",
                "",
                Some("8.8.8.8"),
                "firefox.exe",
                "udp",
                2_000,
                1_000,
                4_000,
                1_000,
                50_000, // 50s
            ),
            sample_conn(
                "c3",
                "beta.rust-lang.org",
                "crates.io",
                Some("9.9.9.9"),
                "cargo",
                "tcp",
                100,
                50,
                80_000,
                5_000,
                80_000, // 20s
            ),
        ];

        // Protocol filter
        let udp_only = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::Udp,
            ConnectionSortColumn::Rate,
            SortDirection::Descending,
            now,
        );
        assert_eq!(udp_only.len(), 1);
        assert_eq!(udp_only[0].id, "c2");

        // Keyword filter across sniff_host, process, ip, chain
        let by_sniff = filter_and_sort_connections(
            &list,
            "CRATES.IO",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(by_sniff.len(), 1);
        assert_eq!(by_sniff[0].id, "c3");

        let by_proc = filter_and_sort_connections(
            &list,
            "firefox",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(by_proc.len(), 1);
        assert_eq!(by_proc[0].id, "c2");

        // Sort by Host ascending (effective_host: alpha.github.com, crates.io, zeta.example.com)
        let by_host = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(
            by_host.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c3", "c1"]
        );

        // Sort by Rate descending
        let by_rate = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Rate,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_rate.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c1", "c3"]
        );

        // Sort by Total descending
        let by_total = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Total,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_total.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c3", "c1", "c2"]
        );

        // Sort by Duration descending (50s, 20s, 10s)
        let by_dur = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Duration,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_dur.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c3", "c1"]
        );
    }
}
