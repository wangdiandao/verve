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
use verve_core::{ClosedConnectionInfo, Revision};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, ModeButtonGroup, ModeOption, ThemeTokens,
    TonalPill, TonalPillTone, ToolbarScrollState, mono_font_family, write_bytes,
    write_throughput_bps,
};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle};

use super::{
    ActivityView, dock_scroll_behavior, prepare_search_needle, render_collapsible_search_bar,
    render_dock_icon_button,
};

pub use detail_sheet::ConnectionDetailSheet;
pub(crate) use detail_sheet::open_connection_detail_sheet;
pub(crate) use model::current_unix_ms;
pub use model::{
    ConnectionSortColumn, ConnectionsViewMode, ProtocolFilter, QuickRuleCandidate, SortDirection,
    build_quick_rule_candidates, extract_domain_suffix, filter_and_sort_connections,
};
pub use quick_rule_sheet::QuickRuleSheet;
pub(crate) use quick_rule_sheet::open_quick_rule_sheet;

use model::{compare_active_connections, compare_closed_connections, connection_matches};
use row::{ConnectionRowSource, render_connection_row, render_table_header};

const SECONDARY_COLS_MIN_WIDTH_PX: f32 = 960.0;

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
    paused_snapshot: Option<Arc<Vec<ConnectionInfo>>>,
    pause_generation: Revision,
    cache: Option<ConnectionsFilterCache>,
    cache_rebuilds: usize,
    list_scroll: UniformListScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
}

impl ConnectionsTabState {
    pub(crate) fn new(cx: &mut Context<ActivityView>) -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            search_open: false,
            view_mode: ConnectionsViewMode::Active,
            protocol_filter: ProtocolFilter::All,
            sort_column: ConnectionSortColumn::Rate,
            sort_direction: SortDirection::Descending,
            paused_snapshot: None,
            pause_generation: 0,
            cache: None,
            cache_rebuilds: 0,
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

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_snapshot.is_some()
    }

    pub(crate) fn cache_rebuilds(&self) -> usize {
        self.cache_rebuilds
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

    pub(crate) fn toggle_pause(&mut self, live_connections: Arc<Vec<ConnectionInfo>>) {
        self.pause_generation = self.pause_generation.saturating_add(1);
        if self.paused_snapshot.is_some() {
            self.paused_snapshot = None;
        } else {
            self.paused_snapshot = Some(live_connections);
        }
    }

    pub(crate) fn active_source(
        &self,
        live_connections: &Arc<Vec<ConnectionInfo>>,
    ) -> Arc<Vec<ConnectionInfo>> {
        self.paused_snapshot
            .as_ref()
            .map_or_else(|| Arc::clone(live_connections), Arc::clone)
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
        let (needle, needle_lower) = prepare_search_needle(&self.search_query);
        let needle_lower = needle_lower.as_deref();
        let mut filtered: Vec<ClosedConnectionInfo> = closed_connections
            .iter()
            .filter(|entry| {
                connection_matches(&entry.info, self.protocol_filter, needle, needle_lower)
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

        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let mut indices = Vec::with_capacity(source.len());
        let mut metrics = ConnectionsMetricsSummary::default();
        for (idx, conn) in source.iter().enumerate() {
            if connection_matches(conn, self.protocol_filter, needle, needle_lower) {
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

        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let mut indices = Vec::with_capacity(source.len());
        let mut metrics = ConnectionsMetricsSummary::default();
        for (idx, entry) in source.iter().enumerate() {
            if connection_matches(&entry.info, self.protocol_filter, needle, needle_lower) {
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
    let viewport_width = f32::from(window.viewport_size().width);
    let show_secondary_cols = viewport_width >= SECONDARY_COLS_MIN_WIDTH_PX;
    let activity = view.store.read(cx).activity().clone();
    let live_is_empty = activity.connections.is_empty();
    let closed_count = activity.closed_connections.len();
    let view_mode = view.connections_state.view_mode();
    let is_paused = view.connections_state.is_paused();
    let protocol_filter = view.connections_state.protocol_filter();
    let has_filters =
        !view.connections_state.query().trim().is_empty() || protocol_filter != ProtocolFilter::All;
    let (sort_col, sort_dir) = view.connections_state.sort();
    let now_unix_ms = current_unix_ms();

    let (row_source, filtered_indices, total_count, metrics) = match view_mode {
        ConnectionsViewMode::Active => {
            let source = view.connections_state.active_source(&activity.connections);
            let total = source.len();
            let (indices, summary) = view
                .connections_state
                .cached_active_indices(&source, activity.connections_rev);
            (
                ConnectionRowSource::Active {
                    source,
                    now_unix_ms,
                },
                indices,
                total,
                summary,
            )
        }
        ConnectionsViewMode::Closed => {
            let source = Arc::clone(&activity.closed_connections);
            let total = source.len();
            let (indices, summary) = view
                .connections_state
                .cached_closed_indices(&source, activity.closed_connections_rev);
            (
                ConnectionRowSource::Closed { source },
                indices,
                total,
                summary,
            )
        }
    };
    let visible_count = filtered_indices.len();

    let search_open = view.connections_state.is_search_open();

    // 1. Inline editorial metrics strip (count, throughput/totals, and compact view/protocol filters)
    let count_text = if visible_count == total_count {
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
                .leading_dot(view_mode == ConnectionsViewMode::Active && !is_paused),
        );

    if view_mode == ConnectionsViewMode::Active && is_paused {
        left_pills = left_pills.child(
            TonalPill::new(rust_i18n::t!("activity.paused_badge").into_owned())
                .tone(TonalPillTone::Warning)
                .leading_dot(true),
        );
    }

    if view_mode == ConnectionsViewMode::Active {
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
    let protocol_group = ModeButtonGroup::new(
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

    let right_filters = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(protocol_group)
        .child(mode_group);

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
    let header_row = render_table_header(
        view_mode,
        sort_col,
        sort_dir,
        show_secondary_cols,
        tokens,
        cx.weak_entity(),
    );

    let empty_title = match view_mode {
        ConnectionsViewMode::Active => {
            rust_i18n::t!("activity.connections.empty_title").into_owned()
        }
        ConnectionsViewMode::Closed => {
            rust_i18n::t!("activity.connections.closed_empty_title").into_owned()
        }
    };

    let table_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(220.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyCanvas::new(empty_title).icon(symbol_icon(Symbol::SWAP_HORIZ).size(px(28.0))),
            )
            .into_any_element()
    } else if visible_count == 0 {
        let mut empty =
            EmptyCanvas::new(rust_i18n::t!("activity.connections.search_empty_title").into_owned())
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
            .min_h(px(220.0))
            .flex()
            .items_center()
            .justify_center()
            .child(empty)
            .into_any_element()
    } else {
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
        .min_h(px(240.0))
        .w_full()
        .rounded(px(24.0))
        .bg(tokens.surface_container_low)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header_row)
        .child(table_body);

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
                rust_i18n::t!("activity.connections.close_all").into_owned(),
                Symbol::DELETE_SWEEP,
                false,
                true,
                live_is_empty,
                move |window, cx| {
                    let _ = close_all_view.update(cx, |this, cx| {
                        this.confirm_close_all_connections(window, cx);
                    });
                },
            );

            dock = dock.child(pause_btn).child(close_all_btn);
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

    (body, dock.into_any_element())
}
