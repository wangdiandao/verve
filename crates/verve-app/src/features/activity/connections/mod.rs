//! Connections tab: Concept C inline metrics strip, borderless `24px` tonal sortable table,
//! contextual bottom [`FloatingActionDock`], pause-snapshot freeze, detail side sheet, and
//! quick-rule side sheet.

pub mod detail_sheet;
pub mod model;
pub mod quick_rule_sheet;
mod row;

use std::collections::VecDeque;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, IntoElement, ParentElement, SharedString, Styled,
    Subscription, UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_material::{Button, ControlSize, Scrollbar, TextFieldEvent, TextFieldState};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ConnectionInfo;
use verve_core::{ClosedConnectionInfo, ConnectionStatsSnapshot, Revision, TrafficBucket};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, ModeButtonGroup, ModeOption, ThemeTokens,
    TonalPill, TonalPillTone, ToolbarScrollState, mono_font_family, write_bytes,
    write_throughput_bps,
};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle};

use super::{
    ActivityView, dock_scroll_behavior, render_collapsible_search_bar, render_dock_icon_button,
};

pub use detail_sheet::ConnectionDetailSheet;
pub(crate) use detail_sheet::open_connection_detail_sheet;
pub(crate) use model::current_unix_ms;
pub use model::{
    ConnectionSortColumn, ConnectionsViewMode, ProtocolFilter, QuickRuleCandidate, SortDirection,
    StatsSortColumn, build_quick_rule_candidates, build_quick_rule_candidates_from_bucket,
    build_quick_rule_candidates_from_domain_bucket,
    build_quick_rule_candidates_from_process_bucket, extract_domain_suffix,
    filter_and_sort_connections, rule_type_needs_no_resolve,
};
pub use quick_rule_sheet::QuickRuleSheet;
pub(crate) use quick_rule_sheet::{open_quick_rule_sheet, open_quick_rule_sheet_from_candidates};

use model::{
    PreparedConnectionQuery, bucket_matches_prepared, compare_active_connections,
    compare_closed_connections, compare_traffic_buckets, connection_matches_prepared,
};
use row::{
    ConnectionRowSource, render_connection_row, render_stats_row, render_stats_table_header,
    render_table_header,
};

const SECONDARY_COLS_MIN_WIDTH_PX: f32 = 904.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectionsCacheKey {
    view_mode: ConnectionsViewMode,
    source_rev: Revision,
    paused: bool,
    query: String,
    protocol_filter: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ConnectionsMetricsSummary {
    pub(crate) total_down_bps: u64,
    pub(crate) total_up_bps: u64,
    pub(crate) total_down_bytes: u64,
    pub(crate) total_up_bytes: u64,
}

struct ConnectionsFilterCache {
    key: ConnectionsCacheKey,
    filtered_indices: Arc<Vec<usize>>,
    metrics: ConnectionsMetricsSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StatsCacheKey {
    view_mode: ConnectionsViewMode,
    source_rev: Revision,
    paused: bool,
    query: String,
    unknown_label: String,
    sort_column: StatsSortColumn,
    sort_direction: SortDirection,
}

struct StatsFilterCache {
    key: StatsCacheKey,
    filtered_indices: Arc<Vec<usize>>,
    metrics: ConnectionsMetricsSummary,
    max_total_bytes: u64,
}

/// Scoped UI state owned by [`ActivityView`] for the Connections tab.
pub(crate) struct ConnectionsTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    search_open: bool,
    view_mode: ConnectionsViewMode,
    protocol_filter: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    stats_sort_column: StatsSortColumn,
    stats_sort_direction: SortDirection,
    paused_snapshot: Option<Arc<Vec<ConnectionInfo>>>,
    paused_kernel_generation: u64,
    paused_stats: Option<Arc<ConnectionStatsSnapshot>>,
    pause_generation: Revision,
    cache: Option<ConnectionsFilterCache>,
    cache_rebuilds: usize,
    stats_cache: Option<StatsFilterCache>,
    stats_cache_rebuilds: usize,
    list_scroll: UniformListScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
}

impl ConnectionsTabState {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            search_open: false,
            view_mode: ConnectionsViewMode::Active,
            protocol_filter: ProtocolFilter::All,
            sort_column: ConnectionSortColumn::Rate,
            sort_direction: SortDirection::Descending,
            stats_sort_column: StatsSortColumn::Total,
            stats_sort_direction: SortDirection::Descending,
            paused_snapshot: None,
            paused_kernel_generation: 0,
            paused_stats: None,
            pause_generation: 0,
            cache: None,
            cache_rebuilds: 0,
            stats_cache: None,
            stats_cache_rebuilds: 0,
            list_scroll: UniformListScrollHandle::new(),
            dock_scroll_state: cx.new(|_| ToolbarScrollState::new()),
        }
    }

    pub(crate) fn is_search_open(&self) -> bool {
        self.search_open || !self.search_query.is_empty()
    }

    pub(crate) fn open_search(&mut self, window: &mut Window, cx: &mut Context<ActivityView>) {
        self.search_open = true;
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
            }
        } else {
            self.open_search(window, cx);
        }
    }

    pub(crate) fn query(&self) -> &str {
        &self.search_query
    }

    pub(crate) fn view_mode(&self) -> ConnectionsViewMode {
        self.view_mode
    }

    pub(crate) fn set_view_mode(&mut self, mode: ConnectionsViewMode) {
        self.view_mode = mode;
    }

    pub(crate) fn protocol_filter(&self) -> ProtocolFilter {
        self.protocol_filter
    }

    pub(crate) fn sort(&self) -> (ConnectionSortColumn, SortDirection) {
        (self.sort_column, self.sort_direction)
    }

    pub(crate) fn stats_sort(&self) -> (StatsSortColumn, SortDirection) {
        (self.stats_sort_column, self.stats_sort_direction)
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_snapshot.is_some()
    }

    pub(crate) fn cache_rebuilds(&self) -> usize {
        self.cache_rebuilds
    }

    pub(crate) fn stats_cache_rebuilds(&self) -> usize {
        self.stats_cache_rebuilds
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

    pub(crate) fn toggle_stats_sort(&mut self, column: StatsSortColumn) {
        if self.stats_sort_column == column {
            self.stats_sort_direction = self.stats_sort_direction.toggled();
        } else {
            self.stats_sort_column = column;
            self.stats_sort_direction = column.default_direction();
        }
    }

    pub(crate) fn toggle_pause(
        &mut self,
        live_connections: Arc<Vec<ConnectionInfo>>,
        live_stats: Arc<ConnectionStatsSnapshot>,
        kernel_generation: u64,
    ) {
        self.pause_generation = self.pause_generation.saturating_add(1);
        if self.paused_snapshot.is_some() {
            self.paused_snapshot = None;
            self.paused_stats = None;
        } else {
            self.paused_snapshot = Some(live_connections);
            self.paused_kernel_generation = kernel_generation;
            self.paused_stats = Some(live_stats);
        }
    }

    pub(crate) fn clear_paused_stats(&mut self) {
        if self.paused_stats.is_some() {
            self.pause_generation = self.pause_generation.saturating_add(1);
            self.paused_stats = Some(Arc::new(ConnectionStatsSnapshot::default()));
        }
    }

    pub(crate) fn stats_source(
        &self,
        live_stats: &Arc<ConnectionStatsSnapshot>,
    ) -> Arc<ConnectionStatsSnapshot> {
        self.paused_stats
            .as_ref()
            .map_or_else(|| Arc::clone(live_stats), Arc::clone)
    }

    pub(crate) fn visible_stats_buckets(
        &self,
        live_stats: &Arc<ConnectionStatsSnapshot>,
        unknown_label: &str,
    ) -> Vec<TrafficBucket> {
        let source = self.stats_source(live_stats);
        let slice = match self.view_mode {
            ConnectionsViewMode::ByProcess => source.by_process.as_slice(),
            ConnectionsViewMode::ByDomain => source.by_domain.as_slice(),
            ConnectionsViewMode::Active | ConnectionsViewMode::Closed => return Vec::new(),
        };
        let prepared = PreparedConnectionQuery::new(&self.search_query);
        let mut filtered: Vec<TrafficBucket> = slice
            .iter()
            .filter(|bucket| bucket_matches_prepared(bucket, unknown_label, &prepared))
            .cloned()
            .collect();
        filtered.sort_by(|a, b| {
            compare_traffic_buckets(
                a,
                b,
                unknown_label,
                self.stats_sort_column,
                self.stats_sort_direction,
            )
        });
        filtered
    }

    /// Returns cached `(filtered_indices, metrics, max_total_bytes)` for aggregated By Process /
    /// By Domain traffic buckets, rebuilding only when inputs change.
    pub(crate) fn cached_stats_indices(
        &mut self,
        view_mode: ConnectionsViewMode,
        source: &[TrafficBucket],
        stats_rev: Revision,
        unknown_label: &str,
    ) -> (Arc<Vec<usize>>, ConnectionsMetricsSummary, u64) {
        let paused = self.paused_stats.is_some();
        let source_rev = if paused {
            self.pause_generation
        } else {
            stats_rev
        };
        let trimmed = self.search_query.trim();
        if let Some(cache) = &self.stats_cache
            && cache.key.view_mode == view_mode
            && cache.key.source_rev == source_rev
            && cache.key.paused == paused
            && cache.key.query == trimmed
            && cache.key.unknown_label == unknown_label
            && cache.key.sort_column == self.stats_sort_column
            && cache.key.sort_direction == self.stats_sort_direction
        {
            return (
                Arc::clone(&cache.filtered_indices),
                cache.metrics,
                cache.max_total_bytes,
            );
        }

        let prepared = PreparedConnectionQuery::new(trimmed);
        let mut indices = Vec::with_capacity(source.len());
        let mut metrics = ConnectionsMetricsSummary::default();
        let mut max_total_bytes = 0_u64;
        for (idx, bucket) in source.iter().enumerate() {
            if bucket_matches_prepared(bucket, unknown_label, &prepared) {
                metrics.total_down_bps = metrics.total_down_bps.saturating_add(bucket.download_bps);
                metrics.total_up_bps = metrics.total_up_bps.saturating_add(bucket.upload_bps);
                metrics.total_down_bytes = metrics
                    .total_down_bytes
                    .saturating_add(bucket.download_bytes);
                metrics.total_up_bytes = metrics.total_up_bytes.saturating_add(bucket.upload_bytes);
                max_total_bytes = max_total_bytes.max(bucket.total_bytes());
                indices.push(idx);
            }
        }
        let sort_col = self.stats_sort_column;
        let sort_dir = self.stats_sort_direction;
        indices.sort_by(|&a, &b| {
            compare_traffic_buckets(&source[a], &source[b], unknown_label, sort_col, sort_dir)
        });

        let indices = Arc::new(indices);
        self.stats_cache = Some(StatsFilterCache {
            key: StatsCacheKey {
                view_mode,
                source_rev,
                paused,
                query: trimmed.to_owned(),
                unknown_label: unknown_label.to_owned(),
                sort_column: self.stats_sort_column,
                sort_direction: self.stats_sort_direction,
            },
            filtered_indices: Arc::clone(&indices),
            metrics,
            max_total_bytes,
        });
        self.stats_cache_rebuilds = self.stats_cache_rebuilds.saturating_add(1);
        (indices, metrics, max_total_bytes)
    }

    pub(crate) fn has_matching_active_connection(
        live_connections: &[ConnectionInfo],
        query: &str,
    ) -> bool {
        let prepared = PreparedConnectionQuery::new(query);
        live_connections
            .iter()
            .any(|conn| connection_matches_prepared(conn, ProtocolFilter::All, &prepared))
    }

    pub(crate) fn has_matching_closed_connection(
        closed_connections: &VecDeque<ClosedConnectionInfo>,
        query: &str,
    ) -> bool {
        let prepared = PreparedConnectionQuery::new(query);
        closed_connections
            .iter()
            .any(|entry| connection_matches_prepared(&entry.info, ProtocolFilter::All, &prepared))
    }

    pub(crate) fn active_source(
        &self,
        live_connections: &Arc<Vec<ConnectionInfo>>,
    ) -> Arc<Vec<ConnectionInfo>> {
        self.paused_snapshot
            .as_ref()
            .map_or_else(|| Arc::clone(live_connections), Arc::clone)
    }

    fn scoped(&self) -> bool {
        self.is_paused()
            || !self.search_query.trim().is_empty()
            || self.protocol_filter != ProtocolFilter::All
    }

    pub(crate) fn selection(
        &self,
        activity: &verve_core::ActivitySlice,
    ) -> Option<verve_core::ConnectionSelection> {
        self.scoped().then(|| {
            let source = self.active_source(&activity.connections);
            let query = PreparedConnectionQuery::new(self.search_query.trim());
            verve_core::ConnectionSelection {
                generation: if self.is_paused() {
                    self.paused_kernel_generation
                } else {
                    activity.connection_generation
                },
                targets: source
                    .iter()
                    .filter(|conn| connection_matches_prepared(conn, self.protocol_filter, &query))
                    .map(|conn| (conn.id.clone(), conn.start_unix_ms))
                    .collect(),
            }
        })
    }

    pub(crate) fn visible_connections(
        &self,
        live_connections: &Arc<Vec<ConnectionInfo>>,
        now_unix_ms: u64,
    ) -> Vec<ConnectionInfo> {
        let source = self.active_source(live_connections);
        filter_and_sort_connections(
            &source,
            &self.search_query,
            self.protocol_filter,
            self.sort_column,
            self.sort_direction,
            now_unix_ms,
        )
    }

    pub(crate) fn visible_closed_connections(
        &self,
        closed_connections: &VecDeque<ClosedConnectionInfo>,
    ) -> Vec<ClosedConnectionInfo> {
        let prepared = PreparedConnectionQuery::new(&self.search_query);
        let mut filtered: Vec<ClosedConnectionInfo> = closed_connections
            .iter()
            .filter(|entry| {
                connection_matches_prepared(&entry.info, self.protocol_filter, &prepared)
            })
            .cloned()
            .collect();
        filtered.sort_by(|a, b| {
            compare_closed_connections(a, b, self.sort_column, self.sort_direction)
        });
        filtered
    }

    /// Returns cached `(filtered_indices, metrics)` for active connections,
    /// rebuilding only when `(view_mode, source_rev, paused, query, protocol, sort_col, sort_dir)` changes.
    pub(crate) fn cached_active_indices(
        &mut self,
        source: &[ConnectionInfo],
        connections_rev: Revision,
    ) -> (Arc<Vec<usize>>, ConnectionsMetricsSummary) {
        let paused = self.paused_snapshot.is_some();
        let source_rev = if paused {
            self.pause_generation
        } else {
            connections_rev
        };
        let trimmed = self.search_query.trim();
        if let Some(cache) = &self.cache
            && cache.key.view_mode == ConnectionsViewMode::Active
            && cache.key.source_rev == source_rev
            && cache.key.paused == paused
            && cache.key.query == trimmed
            && cache.key.protocol_filter == self.protocol_filter
            && cache.key.sort_column == self.sort_column
            && cache.key.sort_direction == self.sort_direction
        {
            return (Arc::clone(&cache.filtered_indices), cache.metrics);
        }

        let prepared = PreparedConnectionQuery::new(trimmed);
        let mut indices = Vec::with_capacity(source.len());
        let mut metrics = ConnectionsMetricsSummary::default();
        for (idx, conn) in source.iter().enumerate() {
            if connection_matches_prepared(conn, self.protocol_filter, &prepared) {
                metrics.total_down_bps = metrics.total_down_bps.saturating_add(conn.download_bps);
                metrics.total_up_bps = metrics.total_up_bps.saturating_add(conn.upload_bps);
                metrics.total_down_bytes =
                    metrics.total_down_bytes.saturating_add(conn.download_bytes);
                metrics.total_up_bytes = metrics.total_up_bytes.saturating_add(conn.upload_bytes);
                indices.push(idx);
            }
        }
        let sort_col = self.sort_column;
        let sort_dir = self.sort_direction;
        indices.sort_by(|&a, &b| {
            compare_active_connections(&source[a], &source[b], sort_col, sort_dir)
        });

        let indices = Arc::new(indices);
        self.cache = Some(ConnectionsFilterCache {
            key: ConnectionsCacheKey {
                view_mode: ConnectionsViewMode::Active,
                source_rev,
                paused,
                query: trimmed.to_owned(),
                protocol_filter: self.protocol_filter,
                sort_column: self.sort_column,
                sort_direction: self.sort_direction,
            },
            filtered_indices: Arc::clone(&indices),
            metrics,
        });
        self.cache_rebuilds = self.cache_rebuilds.saturating_add(1);
        (indices, metrics)
    }

    /// Returns cached `(filtered_indices, metrics)` for closed connections keyed by
    /// `(ConnectionsViewMode::Closed, closed_connections_rev, query, protocol, sort_col, sort_dir)`.
    pub(crate) fn cached_closed_indices(
        &mut self,
        source: &VecDeque<ClosedConnectionInfo>,
        closed_connections_rev: Revision,
    ) -> (Arc<Vec<usize>>, ConnectionsMetricsSummary) {
        let trimmed = self.search_query.trim();
        if let Some(cache) = &self.cache
            && cache.key.view_mode == ConnectionsViewMode::Closed
            && cache.key.source_rev == closed_connections_rev
            && !cache.key.paused
            && cache.key.query == trimmed
            && cache.key.protocol_filter == self.protocol_filter
            && cache.key.sort_column == self.sort_column
            && cache.key.sort_direction == self.sort_direction
        {
            return (Arc::clone(&cache.filtered_indices), cache.metrics);
        }

        let prepared = PreparedConnectionQuery::new(trimmed);
        let mut indices = Vec::with_capacity(source.len());
        let mut metrics = ConnectionsMetricsSummary::default();
        for (idx, entry) in source.iter().enumerate() {
            if connection_matches_prepared(&entry.info, self.protocol_filter, &prepared) {
                metrics.total_down_bytes = metrics
                    .total_down_bytes
                    .saturating_add(entry.info.download_bytes);
                metrics.total_up_bytes = metrics
                    .total_up_bytes
                    .saturating_add(entry.info.upload_bytes);
                indices.push(idx);
            }
        }
        let sort_col = self.sort_column;
        let sort_dir = self.sort_direction;
        indices.sort_by(|&a, &b| {
            compare_closed_connections(&source[a], &source[b], sort_col, sort_dir)
        });

        let indices = Arc::new(indices);
        self.cache = Some(ConnectionsFilterCache {
            key: ConnectionsCacheKey {
                view_mode: ConnectionsViewMode::Closed,
                source_rev: closed_connections_rev,
                paused: false,
                query: trimmed.to_owned(),
                protocol_filter: self.protocol_filter,
                sort_column: self.sort_column,
                sort_direction: self.sort_direction,
            },
            filtered_indices: Arc::clone(&indices),
            metrics,
        });
        self.cache_rebuilds = self.cache_rebuilds.saturating_add(1);
        (indices, metrics)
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

/// Opens a destructive confirmation dialog to close all active connections.
pub(crate) fn open_close_all_confirm(
    selection: Option<verve_core::ConnectionSelection>,
    commands: CommandDispatcher,
    shell: &ShellHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(selection) = selection {
        if selection.targets.is_empty() {
            return;
        }
        let count = selection.targets.len();
        let pending = std::cell::Cell::new(Some(selection));
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("activity.connections.close_selected_title", count = count).into_owned(),
            "",
            rust_i18n::t!("activity.connections.close_selected_confirm").into_owned(),
            move |_, _| {
                if let Some(selection) = pending.take() {
                    commands.disconnect_selection(selection);
                }
            },
        )
        .destructive(true);
        shell.open_confirm(spec, window, cx);
        return;
    }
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

/// Renders the Connections tab body (inline metrics strip + borderless `24px` tonal table)
/// and its contextual bottom [`FloatingActionDock`].
pub(crate) fn render_connections_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> (AnyElement, AnyElement) {
    let search_state = view.connections_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let table_width = verve_ui_kit::PageLayout::current(window, cx)
        .wide()
        .content_width();
    let show_secondary_cols = table_width >= px(SECONDARY_COLS_MIN_WIDTH_PX);
    let activity = view.store.read(cx).activity().clone();
    let scoped = view.connections_state.scoped();
    let closed_count = activity.closed_connections.len();
    let view_mode = view.connections_state.view_mode();
    let is_paused = view.connections_state.is_paused();
    let protocol_filter = view.connections_state.protocol_filter();
    let has_filters = !view.connections_state.query().trim().is_empty()
        || (!view_mode.is_stats() && protocol_filter != ProtocolFilter::All);
    let (sort_col, sort_dir) = view.connections_state.sort();
    let (stats_sort_col, stats_sort_dir) = view.connections_state.stats_sort();
    let now_unix_ms = current_unix_ms();
    let unknown_process_label: SharedString = rust_i18n::t!("activity.connections.unknown_process")
        .into_owned()
        .into();

    let (conn_row_source, stats_buckets, stats_max_bytes, filtered_indices, total_count, metrics) =
        match view_mode {
            ConnectionsViewMode::Active => {
                let source = view.connections_state.active_source(&activity.connections);
                let total = source.len();
                let (indices, summary) = view
                    .connections_state
                    .cached_active_indices(&source, activity.connections_rev);
                (
                    Some(ConnectionRowSource::Active {
                        source,
                        now_unix_ms,
                    }),
                    None,
                    0,
                    indices,
                    total,
                    summary,
                )
            }
            ConnectionsViewMode::ByProcess | ConnectionsViewMode::ByDomain => {
                let stats_source = view
                    .connections_state
                    .stats_source(&activity.connection_stats);
                let slice = match view_mode {
                    ConnectionsViewMode::ByProcess => stats_source.by_process.as_slice(),
                    ConnectionsViewMode::ByDomain => stats_source.by_domain.as_slice(),
                    _ => &[],
                };
                let total = slice.len();
                let (indices, summary, max_bytes) = view.connections_state.cached_stats_indices(
                    view_mode,
                    slice,
                    activity.connection_stats_rev,
                    unknown_process_label.as_ref(),
                );
                (None, Some(stats_source), max_bytes, indices, total, summary)
            }
            ConnectionsViewMode::Closed => {
                let source = Arc::clone(&activity.closed_connections);
                let total = source.len();
                let (indices, summary) = view
                    .connections_state
                    .cached_closed_indices(&source, activity.closed_connections_rev);
                (
                    Some(ConnectionRowSource::Closed { source }),
                    None,
                    0,
                    indices,
                    total,
                    summary,
                )
            }
        };
    let visible_count = filtered_indices.len();

    let search_open = view.connections_state.is_search_open();

    // 1. Inline editorial metrics strip (count, throughput/totals, and compact view/protocol filters)
    let count_text = if view_mode.is_stats() {
        if visible_count == total_count {
            rust_i18n::t!(
                "activity.connections.stats_summary_total",
                count = total_count
            )
            .into_owned()
        } else {
            rust_i18n::t!(
                "activity.connections.stats_summary_filtered",
                visible = visible_count,
                total = total_count
            )
            .into_owned()
        }
    } else if visible_count == total_count {
        rust_i18n::t!("activity.connections.summary_total", count = total_count).into_owned()
    } else {
        rust_i18n::t!(
            "activity.connections.summary_filtered",
            visible = visible_count,
            total = total_count
        )
        .into_owned()
    };

    let mut left_pills = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(
            TonalPill::new(count_text)
                .tone(TonalPillTone::Neutral)
                .leading_dot(
                    (view_mode == ConnectionsViewMode::Active || view_mode.is_stats())
                        && !is_paused,
                ),
        );

    if (view_mode == ConnectionsViewMode::Active || view_mode.is_stats()) && is_paused {
        left_pills = left_pills.child(
            TonalPill::new(rust_i18n::t!("activity.paused_badge").into_owned())
                .tone(TonalPillTone::Warning)
                .leading_dot(true),
        );
    }

    if view_mode == ConnectionsViewMode::Active || view_mode.is_stats() {
        let mut down_rate = String::with_capacity(18);
        down_rate.push_str("↓ ");
        write_throughput_bps(&mut down_rate, metrics.total_down_bps);
        let mut up_rate = String::with_capacity(18);
        up_rate.push_str("↑ ");
        write_throughput_bps(&mut up_rate, metrics.total_up_bps);
        left_pills = left_pills
            .child(TonalPill::new(down_rate).tone(TonalPillTone::Primary))
            .child(TonalPill::new(up_rate).tone(TonalPillTone::Secondary));
    }

    if visible_count > 0 || metrics.total_down_bytes > 0 || metrics.total_up_bytes > 0 {
        let mut totals = String::with_capacity(32);
        totals.push_str("↓ ");
        write_bytes(&mut totals, metrics.total_down_bytes);
        totals.push_str(" · ↑ ");
        write_bytes(&mut totals, metrics.total_up_bytes);
        left_pills = left_pills.child(TonalPill::new(totals).tone(TonalPillTone::Neutral));
    }

    let proto_view = cx.weak_entity();
    let protocol_group = (!view_mode.is_stats()).then(|| {
        ModeButtonGroup::new(
            "activity-connections-protocol",
            rust_i18n::t!("activity.connections.protocol_label").into_owned(),
            [
                ModeOption::new(
                    "all",
                    rust_i18n::t!("activity.connections.protocol_all").into_owned(),
                ),
                ModeOption::new(
                    "tcp",
                    rust_i18n::t!("activity.connections.protocol_tcp").into_owned(),
                ),
                ModeOption::new(
                    "udp",
                    rust_i18n::t!("activity.connections.protocol_udp").into_owned(),
                ),
            ],
        )
        .size(ControlSize::ExtraSmall)
        .track(false)
        .selected(protocol_filter.id_str())
        .on_change(move |selected, _, cx| {
            let next = ProtocolFilter::from_id_str(selected.as_ref());
            let _ = proto_view.update(cx, |this, cx| {
                this.set_protocol_filter(next, cx);
            });
        })
    });

    let mode_view = cx.weak_entity();
    let mode_group = ModeButtonGroup::new(
        "activity-connections-view-mode",
        rust_i18n::t!("activity.connections.mode_label").into_owned(),
        [
            ModeOption::new(
                "active",
                rust_i18n::t!("activity.connections.mode_active").into_owned(),
            ),
            ModeOption::new(
                "process",
                rust_i18n::t!("activity.connections.mode_by_process").into_owned(),
            ),
            ModeOption::new(
                "domain",
                rust_i18n::t!("activity.connections.mode_by_domain").into_owned(),
            ),
            ModeOption::new(
                "closed",
                rust_i18n::t!("activity.connections.mode_closed", count = closed_count)
                    .into_owned(),
            ),
        ],
    )
    .size(ControlSize::ExtraSmall)
    .track(false)
    .selected(view_mode.id_str())
    .on_change(move |selected, _, cx| {
        let next = ConnectionsViewMode::from_id_str(selected.as_ref());
        let _ = mode_view.update(cx, |this, cx| {
            this.set_connections_view_mode(next, cx);
        });
    });

    let mut right_filters = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0));
    if let Some(proto) = protocol_group {
        right_filters = right_filters.child(proto);
    }
    right_filters = right_filters.child(mode_group);

    let metrics_strip = div()
        .flex_none()
        .w_full()
        .px(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(left_pills)
        .child(right_filters);

    let collapsible_search = render_collapsible_search_bar(
        "activity-connections-search",
        rust_i18n::t!("activity.connections.search_label").into_owned(),
        rust_i18n::t!("activity.connections.clear_search").into_owned(),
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
        .child(metrics_strip)
        .child(collapsible_search);

    // 2. Borderless 24px tonal data surface (surface_container_lowest, zero 1px gray box grids)
    let header_row = if view_mode.is_stats() {
        render_stats_table_header(
            view_mode,
            stats_sort_col,
            stats_sort_dir,
            show_secondary_cols,
            tokens,
            cx.weak_entity(),
        )
    } else {
        render_table_header(
            view_mode,
            sort_col,
            sort_dir,
            show_secondary_cols,
            tokens,
            cx.weak_entity(),
        )
    };

    let empty_title = match view_mode {
        ConnectionsViewMode::Active => {
            rust_i18n::t!("activity.connections.empty_title").into_owned()
        }
        ConnectionsViewMode::ByProcess | ConnectionsViewMode::ByDomain => {
            rust_i18n::t!("activity.connections.stats_empty_title").into_owned()
        }
        ConnectionsViewMode::Closed => {
            rust_i18n::t!("activity.connections.closed_empty_title").into_owned()
        }
    };

    let table_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyCanvas::new(empty_title)
                    .inline(window.viewport_size().height < px(720.0))
                    .icon(symbol_icon(Symbol::SWAP_HORIZ).size(px(28.0))),
            )
            .into_any_element()
    } else if visible_count == 0 {
        let mut empty =
            EmptyCanvas::new(rust_i18n::t!("activity.connections.search_empty_title").into_owned())
                .inline(true)
                .icon(symbol_icon(Symbol::SEARCH).size(px(28.0)));
        if has_filters {
            let clear_view = cx.weak_entity();
            empty = empty.action(
                Button::tonal(
                    "activity-connections-empty-clear",
                    rust_i18n::t!("activity.connections.clear_search").into_owned(),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = clear_view.update(cx, |this, cx| {
                        this.set_connections_query("", window, cx);
                        this.set_protocol_filter(ProtocolFilter::All, cx);
                    });
                }),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(empty)
            .into_any_element()
    } else if let Some(stats_source) = stats_buckets {
        let indices = Arc::clone(&filtered_indices);
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_store = view.store.clone();
        let row_commands = view.commands.clone();
        let row_shell = view.shell.clone();
        let row_view = cx.weak_entity();
        let row_unknown = unknown_process_label;
        let drill_tooltip: SharedString = rust_i18n::t!("activity.connections.drill_down_tooltip")
            .into_owned()
            .into();
        let quick_rule_tooltip: SharedString =
            rust_i18n::t!("activity.connections.quick_rule_tooltip")
                .into_owned()
                .into();
        let list_id = match view_mode {
            ConnectionsViewMode::ByProcess => "activity-stats-process-list",
            _ => "activity-stats-domain-list",
        };

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .py(px(6.0))
            .child(
                uniform_list(list_id, indices.len(), move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let src_idx = indices[ix];
                            render_stats_row(
                                ix,
                                src_idx,
                                &stats_source,
                                stats_max_bytes,
                                view_mode,
                                show_secondary_cols,
                                &row_tokens,
                                &row_mono,
                                &row_unknown,
                                &row_view,
                                &row_store,
                                &row_commands,
                                &row_shell,
                                &drill_tooltip,
                                &quick_rule_tooltip,
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.connections_state.list_scroll)
                .size_full(),
            )
            .child(Scrollbar::vertical(
                "activity-connections-scrollbar",
                &view.connections_state.list_scroll,
            ))
            .into_any_element()
    } else {
        let row_view = cx.weak_entity();
        let row_source = conn_row_source.expect("Active/Closed modes always supply row_source");
        let indices = Arc::clone(&filtered_indices);
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_store = view.store.clone();
        let row_commands = view.commands.clone();
        let row_shell = view.shell.clone();
        let quick_rule_tooltip: SharedString =
            rust_i18n::t!("activity.connections.quick_rule_tooltip")
                .into_owned()
                .into();
        let close_tooltip: SharedString = rust_i18n::t!("activity.connections.close_tooltip")
            .into_owned()
            .into();
        let list_id = match view_mode {
            ConnectionsViewMode::Active => "activity-connections-list",
            ConnectionsViewMode::Closed => "activity-closed-connections-list",
            ConnectionsViewMode::ByProcess | ConnectionsViewMode::ByDomain => "activity-stats-list",
        };

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .py(px(6.0))
            .child(
                uniform_list(list_id, indices.len(), move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let src_idx = indices[ix];
                            render_connection_row(
                                ix,
                                src_idx,
                                &row_source,
                                &row_view,
                                show_secondary_cols,
                                &row_tokens,
                                &row_mono,
                                &row_store,
                                &row_commands,
                                &row_shell,
                                &quick_rule_tooltip,
                                &close_tooltip,
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.connections_state.list_scroll)
                .size_full(),
            )
            .child(Scrollbar::vertical(
                "activity-connections-scrollbar",
                &view.connections_state.list_scroll,
            ))
            .into_any_element()
    };

    let data_surface = div()
        .flex_1()
        .min_h(px(144.0))
        .w_full()
        .rounded(px(24.0))
        .bg(tokens.surface_container_low)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header_row)
        .child(table_body);

    let body = super::tab_body(&view.tab_scroll, header_block, data_surface);

    // 3. Minimal contextual bottom FloatingActionDock with scroll-aware hide/reveal
    let search_toggle_view = cx.weak_entity();
    let search_toggle_btn = render_dock_icon_button(
        "activity-connections-search-toggle",
        "activity-connections-search-toggle-tip",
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

    let list_base_scroll = view
        .connections_state
        .list_scroll
        .0
        .borrow()
        .base_handle
        .clone();
    let mut dock = FloatingActionDock::new(
        "activity-connections-dock",
        rust_i18n::t!("activity.tab.connections").into_owned(),
    )
    .bottom_offset(px(20.0))
    .track_scroll(&list_base_scroll)
    .scroll_state(&view.connections_state.dock_scroll_state)
    .scroll_behavior(dock_scroll_behavior())
    .child(search_toggle_btn)
    .child(DockDivider::new());

    match view_mode {
        ConnectionsViewMode::Active => {
            let pause_view = cx.weak_entity();
            let pause_btn = render_dock_icon_button(
                "activity-connections-pause",
                "activity-connections-pause-tip",
                if is_paused {
                    rust_i18n::t!("activity.resume").into_owned()
                } else {
                    rust_i18n::t!("activity.pause").into_owned()
                },
                if is_paused {
                    Symbol::PLAY_ARROW
                } else {
                    Symbol::PAUSE
                },
                is_paused,
                false,
                false,
                move |_, cx| {
                    let _ = pause_view.update(cx, |this, cx| {
                        this.toggle_connections_pause(cx);
                    });
                },
            );

            let close_all_view = cx.weak_entity();
            let close_all_btn = render_dock_icon_button(
                "activity-connections-close-all",
                "activity-connections-close-all-tip",
                if scoped {
                    rust_i18n::t!("activity.connections.close_selected").into_owned()
                } else {
                    rust_i18n::t!("activity.connections.close_all").into_owned()
                },
                Symbol::DELETE_SWEEP,
                false,
                true,
                visible_count == 0,
                move |window, cx| {
                    let _ = close_all_view.update(cx, |this, cx| {
                        this.confirm_close_all_connections(window, cx);
                    });
                },
            );

            dock = dock.child(pause_btn).child(close_all_btn);
        }
        ConnectionsViewMode::ByProcess | ConnectionsViewMode::ByDomain => {
            let pause_view = cx.weak_entity();
            let pause_btn = render_dock_icon_button(
                "activity-connections-pause",
                "activity-connections-pause-tip",
                if is_paused {
                    rust_i18n::t!("activity.resume").into_owned()
                } else {
                    rust_i18n::t!("activity.pause").into_owned()
                },
                if is_paused {
                    Symbol::PLAY_ARROW
                } else {
                    Symbol::PAUSE
                },
                is_paused,
                false,
                false,
                move |_, cx| {
                    let _ = pause_view.update(cx, |this, cx| {
                        this.toggle_connections_pause(cx);
                    });
                },
            );

            let reset_view = cx.weak_entity();
            let stats_empty = activity.connection_stats.is_empty();
            let reset_btn = render_dock_icon_button(
                "activity-connections-reset-stats",
                "activity-connections-reset-stats-tip",
                rust_i18n::t!("activity.connections.reset_stats").into_owned(),
                Symbol::DELETE_SWEEP,
                false,
                true,
                stats_empty && total_count == 0,
                move |_, cx| {
                    let _ = reset_view.update(cx, |this, cx| {
                        this.reset_connection_stats(cx);
                    });
                },
            );

            dock = dock.child(pause_btn).child(reset_btn);
        }
        ConnectionsViewMode::Closed => {
            let clear_cmd = view.commands.clone();
            let clear_closed_btn = render_dock_icon_button(
                "activity-connections-clear-closed",
                "activity-connections-clear-closed-tip",
                rust_i18n::t!("activity.connections.clear_closed").into_owned(),
                Symbol::DELETE_SWEEP,
                false,
                true,
                closed_count == 0,
                move |_, _| {
                    clear_cmd.clear_closed_connections();
                },
            );
            dock = dock.child(clear_closed_btn);
        }
    }

    let weak = cx.weak_entity();
    dock = dock.child(render_dock_icon_button(
        "activity-usage",
        "activity-usage-tip",
        rust_i18n::t!("activity.usage.title").into_owned(),
        Symbol::HISTORY,
        false,
        false,
        false,
        move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.open_usage_history(window, cx));
        },
    ));
    (body, dock.into_any_element())
}
