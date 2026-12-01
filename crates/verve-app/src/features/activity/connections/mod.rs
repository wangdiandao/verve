//! Connections tab: compact single-row toolbar, responsive sortable table,
//! pause-snapshot freeze, detail side sheet, and quick-rule side sheet.

pub mod detail_sheet;
pub mod model;
pub mod quick_rule_sheet;
mod row;

use std::collections::VecDeque;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Styled,
    Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder, px, uniform_list,
};
use gpui_material::{
    ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize, IconButton, IconButtonVariant,
    TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ConnectionInfo;
use verve_core::{ClosedConnectionInfo, Revision};
use verve_ui_kit::{
    EmptyState, ThemeTokens, format_throughput_bps, mono_font_family, segmented_group,
};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle};

use super::{ActivityView, prepare_search_needle};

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

const SECONDARY_COLS_MIN_WIDTH_PX: f32 = 900.0;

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

struct ConnectionsFilterCache {
    key: ConnectionsCacheKey,
    filtered_indices: Arc<Vec<usize>>,
    total_down_bps: u64,
    total_up_bps: u64,
}

/// Scoped UI state owned by [`ActivityView`] for the Connections tab.
pub(crate) struct ConnectionsTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    view_mode: ConnectionsViewMode,
    protocol_filter: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    paused_snapshot: Option<Arc<Vec<ConnectionInfo>>>,
    pause_generation: Revision,
    cache: Option<ConnectionsFilterCache>,
    cache_rebuilds: usize,
    list_scroll: UniformListScrollHandle,
}

impl ConnectionsTabState {
    pub(crate) fn new() -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            view_mode: ConnectionsViewMode::Active,
            protocol_filter: ProtocolFilter::All,
            sort_column: ConnectionSortColumn::Rate,
            sort_direction: SortDirection::Descending,
            paused_snapshot: None,
            pause_generation: 0,
            cache: None,
            cache_rebuilds: 0,
            list_scroll: UniformListScrollHandle::new(),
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

    /// Returns cached `(filtered_indices, total_down_bps, total_up_bps)` for active connections,
    /// rebuilding only when `(view_mode, source_rev, paused, query, protocol, sort_col, sort_dir)` changes.
    pub(crate) fn cached_active_indices(
        &mut self,
        source: &[ConnectionInfo],
        connections_rev: Revision,
    ) -> (Arc<Vec<usize>>, u64, u64) {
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
            return (
                Arc::clone(&cache.filtered_indices),
                cache.total_down_bps,
                cache.total_up_bps,
            );
        }

        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let mut indices = Vec::with_capacity(source.len());
        let mut total_down_bps: u64 = 0;
        let mut total_up_bps: u64 = 0;
        for (idx, conn) in source.iter().enumerate() {
            if connection_matches(conn, self.protocol_filter, needle, needle_lower) {
                total_down_bps = total_down_bps.saturating_add(conn.download_bps);
                total_up_bps = total_up_bps.saturating_add(conn.upload_bps);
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
            total_down_bps,
            total_up_bps,
        });
        self.cache_rebuilds = self.cache_rebuilds.saturating_add(1);
        (indices, total_down_bps, total_up_bps)
    }

    /// Returns cached `filtered_indices` for closed connections keyed by
    /// `(ConnectionsViewMode::Closed, closed_connections_rev, query, protocol, sort_col, sort_dir)`.
    pub(crate) fn cached_closed_indices(
        &mut self,
        source: &VecDeque<ClosedConnectionInfo>,
        closed_connections_rev: Revision,
    ) -> Arc<Vec<usize>> {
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
            return Arc::clone(&cache.filtered_indices);
        }

        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let mut indices: Vec<usize> = source
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                connection_matches(&entry.info, self.protocol_filter, needle, needle_lower)
                    .then_some(idx)
            })
            .collect();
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
            total_down_bps: 0,
            total_up_bps: 0,
        });
        self.cache_rebuilds = self.cache_rebuilds.saturating_add(1);
        indices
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

/// Renders the Connections tab with a compact 1-row toolbar (with inline count & rate)
/// and responsive virtualized table.
pub(crate) fn render_connections_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> AnyElement {
    let search_state = view.connections_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let show_secondary_cols = window.viewport_size().width >= px(SECONDARY_COLS_MIN_WIDTH_PX);
    let activity = view.store.read(cx).activity().clone();
    let live_is_empty = activity.connections.is_empty();
    let closed_count = activity.closed_connections.len();
    let view_mode = view.connections_state.view_mode();
    let is_paused = view.connections_state.is_paused();
    let protocol_filter = view.connections_state.protocol_filter();
    let (sort_col, sort_dir) = view.connections_state.sort();
    let now_unix_ms = current_unix_ms();

    let (row_source, filtered_indices, total_count, total_down_bps, total_up_bps) = match view_mode
    {
        ConnectionsViewMode::Active => {
            let source = view.connections_state.active_source(&activity.connections);
            let total = source.len();
            let (indices, down_bps, up_bps) = view
                .connections_state
                .cached_active_indices(&source, activity.connections_rev);
            (
                ConnectionRowSource::Active {
                    source,
                    now_unix_ms,
                },
                indices,
                total,
                down_bps,
                up_bps,
            )
        }
        ConnectionsViewMode::Closed => {
            let source = Arc::clone(&activity.closed_connections);
            let total = source.len();
            let indices = view
                .connections_state
                .cached_closed_indices(&source, activity.closed_connections_rev);
            (ConnectionRowSource::Closed { source }, indices, total, 0, 0)
        }
    };
    let visible_count = filtered_indices.len();

    // 1. Compact single-row toolbar
    let mode_view = cx.weak_entity();
    let mode_group = segmented_group(
        ButtonGroup::connected(
            "activity-connections-view-mode",
            rust_i18n::t!("activity.connections.mode_label").into_owned(),
            [
                ButtonGroupItem::new(
                    "active",
                    rust_i18n::t!("activity.connections.mode_active").into_owned(),
                ),
                ButtonGroupItem::new(
                    "closed",
                    rust_i18n::t!("activity.connections.mode_closed", count = closed_count)
                        .into_owned(),
                ),
            ],
        )
        .size(ControlSize::Small)
        .selection(
            ButtonGroupSelection::SingleRequired,
            [view_mode.id_str().into()],
        )
        .on_change(move |selected, _, cx| {
            if let Some(first) = selected.first() {
                let next = ConnectionsViewMode::from_id_str(first.as_ref());
                let _ = mode_view.update(cx, |this, cx| {
                    this.set_connections_view_mode(next, cx);
                });
            }
        }),
    );

    let search_field = div().flex_1().min_w(px(140.0)).max_w(px(260.0)).child(
        TextField::outlined(
            "activity-connections-search",
            rust_i18n::t!("activity.connections.search_label").into_owned(),
            &search_state,
        )
        .show_label(false)
        .leading(symbol_icon(Symbol::SEARCH))
        .clearable(true)
        .clear_label(rust_i18n::t!("activity.connections.clear_search").into_owned())
        .min_height(px(34.0)),
    );

    let proto_view = cx.weak_entity();
    let protocol_group = segmented_group(
        ButtonGroup::connected(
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
        .size(ControlSize::Small)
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
        }),
    );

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

    let inline_meta = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded_full()
                .bg(tokens.surface_container_high)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(count_text),
        )
        .when(
            view_mode == ConnectionsViewMode::Active && is_paused,
            |row| {
                row.child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(tokens.warning_container)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_warning_container)
                        .child(rust_i18n::t!("activity.paused_badge").into_owned()),
                )
            },
        )
        .when(view_mode == ConnectionsViewMode::Active, |row| {
            row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .font_family(mono_font.clone())
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(format!("↓{}", format_throughput_bps(total_down_bps)))
                    .child(format!("↑{}", format_throughput_bps(total_up_bps))),
            )
        });

    let mut action_btns = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0));

    match view_mode {
        ConnectionsViewMode::Active => {
            let pause_view = cx.weak_entity();
            let pause_btn = IconButton::new(
                "activity-connections-pause",
                if is_paused {
                    rust_i18n::t!("activity.resume").into_owned()
                } else {
                    rust_i18n::t!("activity.pause").into_owned()
                },
                symbol_icon(if is_paused {
                    Symbol::PLAY_ARROW
                } else {
                    Symbol::PAUSE
                }),
            )
            .size(ControlSize::Small)
            .variant(if is_paused {
                IconButtonVariant::FilledTonal
            } else {
                IconButtonVariant::Outlined
            })
            .on_activate(move |_, cx| {
                let _ = pause_view.update(cx, |this, cx| {
                    this.toggle_connections_pause(cx);
                });
            });

            let close_all_view = cx.weak_entity();
            let close_all_btn = IconButton::new(
                "activity-connections-close-all",
                rust_i18n::t!("activity.connections.close_all").into_owned(),
                symbol_icon(Symbol::DELETE_SWEEP),
            )
            .size(ControlSize::Small)
            .variant(IconButtonVariant::Outlined)
            .disabled(live_is_empty)
            .on_activate(move |window, cx| {
                let _ = close_all_view.update(cx, |this, cx| {
                    this.confirm_close_all_connections(window, cx);
                });
            });

            action_btns = action_btns.child(pause_btn).child(close_all_btn);
        }
        ConnectionsViewMode::Closed => {
            let clear_cmd = view.commands.clone();
            let clear_closed_btn = IconButton::new(
                "activity-connections-clear-closed",
                rust_i18n::t!("activity.connections.clear_closed").into_owned(),
                symbol_icon(Symbol::DELETE_SWEEP),
            )
            .size(ControlSize::Small)
            .variant(IconButtonVariant::Outlined)
            .disabled(closed_count == 0)
            .on_activate(move |_, _| {
                clear_cmd.clear_closed_connections();
            });
            action_btns = action_btns.child(clear_closed_btn);
        }
    }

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
                .min_w(px(280.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(mode_group)
                .child(search_field)
                .child(protocol_group),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(inline_meta)
                .child(action_btns),
        );

    // 2. Table container with sortable header + virtualized body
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
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(empty_title, "").borderless())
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
                    rust_i18n::t!("activity.connections.search_empty_title").into_owned(),
                    "",
                )
                .borderless(),
            )
            .into_any_element()
    } else {
        let indices = Arc::clone(&filtered_indices);
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_store = view.store.clone();
        let row_commands = view.commands.clone();
        let row_shell = view.shell.clone();
        let list_id = match view_mode {
            ConnectionsViewMode::Active => "activity-connections-list",
            ConnectionsViewMode::Closed => "activity-closed-connections-list",
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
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
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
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
        .child(table_card)
        .into_any_element()
}
