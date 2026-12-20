//! Logs tab: Concept C borderless `24px` `surface_container_lowest` virtualized monospace
//! reverse-chronological log stream with semantic M3 level pills, contextual bottom
//! [`FloatingActionDock`], pause buffer freeze, clear, export, and one-click clipboard copy.

use std::collections::VecDeque;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, Global, Hsla, InteractiveElement,
    IntoElement, ParentElement, ScrollStrategy, SharedString, StatefulInteractiveElement, Styled,
    Subscription, UniformListScrollHandle, Window, div, point, px, uniform_list,
};
use gpui_material::{
    Button, ControlSize, Scrollbar, SelectableText, Text, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{LogEntry, LogLevel};
use verve_core::{Revision, log_level_rank};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, ModeButtonGroup, ModeOption, ThemeTokens,
    TonalPill, TonalPillTone, ToolbarScrollState, format_unix_time_hms_ms, mono_font_family,
};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;

use super::{
    ActivityView, contains_ignore_case, dock_scroll_behavior, prepare_search_needle,
    render_collapsible_search_bar, render_dock_icon_button, render_row_icon_button,
};

const LOG_ROW_HEIGHT_PX: f32 = 40.0;
const LOG_AUTO_PAUSE_THRESHOLD_PX: f32 = 12.0;
const LOG_AUTO_RESUME_THRESHOLD_PX: f32 = 2.0;

/// Parses `SyncableConfig::log_level` into a typed [`LogLevel`], defaulting to [`LogLevel::Info`].
pub fn parse_kernel_log_level(raw: &str) -> LogLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "debug" => LogLevel::Debug,
        "warning" | "warn" => LogLevel::Warning,
        "error" => LogLevel::Error,
        "silent" => LogLevel::Silent,
        _ => LogLevel::Info,
    }
}

/// Severity level threshold filter (`>=`) for the live kernel log stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogLevelFilter {
    /// Show log lines of all severity levels.
    #[default]
    All,
    /// Show `Debug` and more severe (`>= Debug`) lines.
    Debug,
    /// Show `Info` and more severe (`>= Info`) lines.
    Info,
    /// Show `Warning` and more severe (`>= Warning`) lines.
    Warning,
    /// Show only `Error` (`>= Error`) lines.
    Error,
}

impl LogLevelFilter {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Parses a [`LogLevelFilter`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => Self::All,
        }
    }

    /// Converts this UI threshold into an optional minimum [`LogLevel`] for `verve-core` export.
    pub const fn min_level(self) -> Option<LogLevel> {
        match self {
            Self::All => None,
            Self::Debug => Some(LogLevel::Debug),
            Self::Info => Some(LogLevel::Info),
            Self::Warning => Some(LogLevel::Warning),
            Self::Error => Some(LogLevel::Error),
        }
    }

    /// Returns `true` when `level` meets or exceeds this `>=` severity threshold.
    pub const fn matches(self, level: LogLevel) -> bool {
        match self.min_level() {
            None => true,
            Some(min) => log_level_rank(level) >= log_level_rank(min),
        }
    }

    /// Returns `true` when this filter option can produce rows under `kernel_log_level`.
    ///
    /// `All` is always enabled; concrete severity levels strictly below `kernel_log_level`
    /// (for example `Debug` and `Info` when the kernel streams at `Warning`) are disabled.
    pub const fn is_available_for_kernel_level(self, kernel_log_level: LogLevel) -> bool {
        match self.min_level() {
            None => true,
            Some(min) => log_level_rank(min) >= log_level_rank(kernel_log_level),
        }
    }
}

/// Returns the canonical uppercase severity tag for `level`.
pub const fn log_level_tag(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO",
        LogLevel::Warning => "WARN",
        LogLevel::Error => "ERROR",
        LogLevel::Silent => "SILENT",
    }
}

/// Formats `entry` as `[LEVEL] payload` for clipboard copy.
pub fn format_log_copy_line(entry: &LogEntry) -> String {
    format!("[{}] {}", log_level_tag(entry.level), entry.payload)
}

fn log_matches(
    entry: &LogEntry,
    level_filter: LogLevelFilter,
    needle: &str,
    needle_lower: Option<&str>,
) -> bool {
    if !level_filter.matches(entry.level) {
        return false;
    }
    needle.is_empty() || contains_ignore_case(&entry.payload, needle, needle_lower)
}

/// Filters `logs` by severity level and case-insensitive substring query on `payload`,
/// returning entries in reverse chronological order (newest first).
pub fn filter_logs(logs: &[LogEntry], level_filter: LogLevelFilter, query: &str) -> Vec<LogEntry> {
    let (needle, needle_lower) = prepare_search_needle(query);
    let needle_lower = needle_lower.as_deref();
    logs.iter()
        .rev()
        .filter(|entry| log_matches(entry, level_filter, needle, needle_lower))
        .cloned()
        .collect()
}

/// Copies `entry` (`[LEVEL] payload`) to the clipboard and emits an informational toast.
pub(crate) fn copy_log_to_clipboard(entry: &LogEntry, commands: &CommandDispatcher, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(format_log_copy_line(entry)));
    commands.notify_info(rust_i18n::t!("activity.logs.copied_toast").into_owned());
}

fn level_pill_colors(level: LogLevel, tokens: &ThemeTokens) -> (Hsla, Hsla) {
    match level {
        LogLevel::Error => (tokens.error_container, tokens.on_error_container),
        LogLevel::Warning => (tokens.warning_container, tokens.on_warning_container),
        LogLevel::Info => (tokens.info_container, tokens.on_info_container),
        LogLevel::Debug | LogLevel::Silent => {
            (tokens.surface_container_high, tokens.on_surface_variant)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogsCacheKey {
    source_rev: Revision,
    paused: bool,
    level_filter: LogLevelFilter,
    query: String,
}

struct LogsFilterCache {
    key: LogsCacheKey,
    filtered_indices: Arc<Vec<usize>>,
}

/// Private pure-data session state for the Logs tab.
///
/// Stored as a module-local GPUI [`Global`] so filter preferences survive route switches without
/// holding any `Entity` or `TelemetryLease` across unmounts.
#[derive(Debug, Clone, Default)]
struct LogsSession {
    search_query: String,
    search_open: bool,
    level_filter: LogLevelFilter,
}

impl Global for LogsSession {}

/// Scoped UI state owned by [`ActivityView`] for the Logs tab.
pub(crate) struct LogsTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    search_open: bool,
    level_filter: LogLevelFilter,
    paused_logs: Option<Arc<VecDeque<LogEntry>>>,
    paused_tail_anchor: Option<(u64, String)>,
    manual_paused: bool,
    auto_paused: bool,
    pause_generation: Revision,
    cache: Option<LogsFilterCache>,
    cache_rebuilds: usize,
    list_scroll: UniformListScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
}

impl LogsTabState {
    pub(crate) fn new(cx: &mut Context<ActivityView>) -> Self {
        let session = cx.try_global::<LogsSession>().cloned().unwrap_or_default();
        Self {
            search_state: None,
            _search_sub: None,
            search_query: session.search_query,
            search_open: session.search_open,
            level_filter: session.level_filter,
            paused_logs: None,
            paused_tail_anchor: None,
            manual_paused: false,
            auto_paused: false,
            pause_generation: 0,
            cache: None,
            cache_rebuilds: 0,
            list_scroll: UniformListScrollHandle::new(),
            dock_scroll_state: cx.new(|_| ToolbarScrollState::new()),
        }
    }

    fn persist_session(&self, cx: &mut App) {
        cx.set_global(LogsSession {
            search_query: self.search_query.clone(),
            search_open: self.search_open,
            level_filter: self.level_filter,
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

    pub(crate) fn query(&self) -> &str {
        &self.search_query
    }

    pub(crate) fn level_filter(&self) -> LogLevelFilter {
        self.level_filter
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_logs.is_some()
    }

    pub(crate) fn is_auto_paused(&self) -> bool {
        self.auto_paused && self.paused_logs.is_some()
    }

    pub(crate) fn cache_rebuilds(&self) -> usize {
        self.cache_rebuilds
    }

    pub(crate) fn set_level_filter(&mut self, filter: LogLevelFilter, cx: &mut App) {
        self.level_filter = filter;
        self.persist_session(cx);
    }

    fn engage_pause(&mut self, live_logs: Arc<VecDeque<LogEntry>>, manual: bool) {
        self.pause_generation = self.pause_generation.saturating_add(1);
        self.paused_tail_anchor = live_logs
            .back()
            .map(|entry| (entry.timestamp_unix_ms, entry.payload.clone()));
        self.paused_logs = Some(live_logs);
        if manual {
            self.manual_paused = true;
            self.auto_paused = false;
        } else {
            self.auto_paused = true;
        }
    }

    fn resume(&mut self) {
        if self.paused_logs.is_some() || self.manual_paused || self.auto_paused {
            self.pause_generation = self.pause_generation.saturating_add(1);
        }
        self.paused_logs = None;
        self.paused_tail_anchor = None;
        self.manual_paused = false;
        self.auto_paused = false;
    }

    pub(crate) fn toggle_pause(&mut self, live_logs: Arc<VecDeque<LogEntry>>) {
        if self.paused_logs.is_some() {
            self.resume();
        } else {
            self.engage_pause(live_logs, true);
        }
    }

    pub(crate) fn jump_to_top_and_resume(&mut self) {
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.list_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
        self.resume();
    }

    pub(crate) fn sync_scroll_offset(
        &mut self,
        scroll_top_px: f32,
        live_logs: &Arc<VecDeque<LogEntry>>,
    ) -> bool {
        if !self.is_paused() && scroll_top_px > LOG_AUTO_PAUSE_THRESHOLD_PX && !live_logs.is_empty()
        {
            self.engage_pause(Arc::clone(live_logs), false);
            return true;
        }
        if self.auto_paused && !self.manual_paused && scroll_top_px <= LOG_AUTO_RESUME_THRESHOLD_PX
        {
            self.resume();
            return true;
        }
        false
    }

    pub(crate) fn set_scroll_top_and_sync(
        &mut self,
        scroll_top_px: f32,
        live_logs: &Arc<VecDeque<LogEntry>>,
    ) -> bool {
        let clamped = scroll_top_px.max(0.0);
        self.list_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(-clamped)));
        self.sync_scroll_offset(clamped, live_logs)
    }

    pub(crate) fn current_scroll_top_px(&self) -> f32 {
        (-f32::from(self.list_scroll.0.borrow().base_handle.offset().y)).max(0.0)
    }

    pub(crate) fn pending_new_count(&self, live_logs: &VecDeque<LogEntry>) -> usize {
        if !self.is_paused() || live_logs.is_empty() {
            return 0;
        }
        let (needle, needle_lower) = prepare_search_needle(&self.search_query);
        let needle_lower = needle_lower.as_deref();
        count_new_matching_logs(
            live_logs,
            self.paused_tail_anchor.as_ref(),
            self.level_filter,
            needle,
            needle_lower,
        )
    }

    pub(crate) fn clear_paused_buffer(&mut self) {
        if self.paused_logs.is_some() {
            self.pause_generation = self.pause_generation.saturating_add(1);
            self.paused_logs = Some(Arc::new(VecDeque::new()));
            self.paused_tail_anchor = None;
        }
    }

    pub(crate) fn source_logs(
        &self,
        live_logs: &Arc<VecDeque<LogEntry>>,
    ) -> Arc<VecDeque<LogEntry>> {
        self.paused_logs
            .as_ref()
            .map_or_else(|| Arc::clone(live_logs), Arc::clone)
    }

    pub(crate) fn visible_logs(&self, live_logs: &Arc<VecDeque<LogEntry>>) -> Vec<LogEntry> {
        let source = self.source_logs(live_logs);
        let (needle, needle_lower) = prepare_search_needle(&self.search_query);
        let needle_lower = needle_lower.as_deref();
        source
            .iter()
            .rev()
            .filter(|entry| log_matches(entry, self.level_filter, needle, needle_lower))
            .cloned()
            .collect()
    }

    /// Returns `None` when unfiltered (`LogLevelFilter::All` and empty query), allowing
    /// zero-allocation reverse indexing into `source[len - 1 - ix]`. Otherwise returns a
    /// cached `Arc<Vec<usize>>` of reverse-chronological indices into `source`.
    pub(crate) fn filtered_indices(
        &mut self,
        source: &VecDeque<LogEntry>,
        logs_rev: Revision,
    ) -> Option<Arc<Vec<usize>>> {
        let trimmed = self.search_query.trim();
        if self.level_filter == LogLevelFilter::All && trimmed.is_empty() {
            return None;
        }
        let paused = self.paused_logs.is_some();
        let source_rev = if paused {
            self.pause_generation
        } else {
            logs_rev
        };
        if let Some(cache) = &self.cache
            && cache.key.source_rev == source_rev
            && cache.key.paused == paused
            && cache.key.level_filter == self.level_filter
            && cache.key.query == trimmed
        {
            return Some(Arc::clone(&cache.filtered_indices));
        }

        let (needle, needle_lower) = prepare_search_needle(trimmed);
        let needle_lower = needle_lower.as_deref();
        let indices: Vec<usize> = source
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(idx, entry)| {
                log_matches(entry, self.level_filter, needle, needle_lower).then_some(idx)
            })
            .collect();
        let indices = Arc::new(indices);
        self.cache = Some(LogsFilterCache {
            key: LogsCacheKey {
                source_rev,
                paused,
                level_filter: self.level_filter,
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
        let desired_placeholder = rust_i18n::t!("activity.logs.search_placeholder").into_owned();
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
                if this.logs_state.search_query != next {
                    this.logs_state.search_query = next;
                    this.logs_state.persist_session(cx);
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }
}

fn count_new_matching_logs(
    live_logs: &VecDeque<LogEntry>,
    anchor: Option<&(u64, String)>,
    level_filter: LogLevelFilter,
    needle: &str,
    needle_lower: Option<&str>,
) -> usize {
    let start_idx = match anchor {
        None => 0,
        Some((ts, payload)) => live_logs
            .iter()
            .rposition(|entry| entry.timestamp_unix_ms == *ts && entry.payload == *payload)
            .map_or(0, |pos| pos + 1),
    };
    live_logs
        .iter()
        .skip(start_idx)
        .filter(|entry| log_matches(entry, level_filter, needle, needle_lower))
        .count()
}

/// Renders the Logs tab body (inline meta pills + borderless `24px` `surface_container_lowest`
/// monospace virtualized stream) and its contextual bottom [`FloatingActionDock`].
pub(crate) fn render_logs_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> (AnyElement, AnyElement) {
    let search_state = view.logs_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let (activity, kernel_log_level) = {
        let store = view.store.read(cx);
        (
            store.activity().clone(),
            parse_kernel_log_level(&store.settings().syncable.log_level),
        )
    };
    let scroll_top = view.logs_state.current_scroll_top_px();
    view.logs_state
        .sync_scroll_offset(scroll_top, &activity.logs);

    let live_is_empty = activity.logs.is_empty();
    let source_logs = view.logs_state.source_logs(&activity.logs);
    let total_count = source_logs.len();
    let filtered_indices = view
        .logs_state
        .filtered_indices(&source_logs, activity.logs_rev);
    let visible_count = filtered_indices
        .as_ref()
        .map_or(total_count, |indices| indices.len());
    let level_filter = view.logs_state.level_filter();
    let is_paused = view.logs_state.is_paused();
    let pending_new_count = view.logs_state.pending_new_count(&activity.logs);
    let has_filters =
        !view.logs_state.query().trim().is_empty() || level_filter != LogLevelFilter::All;

    let search_open = view.logs_state.is_search_open();

    // 1. Inline meta strip (line count + paused state + level filter switcher)
    let count_text = if visible_count == total_count {
        rust_i18n::t!("activity.logs.count_total", count = total_count).into_owned()
    } else {
        rust_i18n::t!(
            "activity.logs.count_filtered",
            visible = visible_count,
            total = total_count
        )
        .into_owned()
    };

    let mut meta_left = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(
            TonalPill::new(count_text)
                .tone(TonalPillTone::Neutral)
                .leading_dot(!is_paused && total_count > 0),
        );

    if is_paused {
        meta_left = meta_left.child(
            TonalPill::new(rust_i18n::t!("activity.paused_badge").into_owned())
                .tone(TonalPillTone::Warning)
                .leading_dot(true),
        );
    }

    let level_view = cx.weak_entity();
    let level_group = ModeButtonGroup::new(
        "activity-logs-level",
        rust_i18n::t!("activity.logs.level_label").into_owned(),
        [
            ModeOption::new("all", rust_i18n::t!("activity.logs.level_all").into_owned()),
            ModeOption::new(
                "debug",
                rust_i18n::t!("activity.logs.level_debug").into_owned(),
            )
            .disabled(!LogLevelFilter::Debug.is_available_for_kernel_level(kernel_log_level)),
            ModeOption::new(
                "info",
                rust_i18n::t!("activity.logs.level_info").into_owned(),
            )
            .disabled(!LogLevelFilter::Info.is_available_for_kernel_level(kernel_log_level)),
            ModeOption::new(
                "warning",
                rust_i18n::t!("activity.logs.level_warning").into_owned(),
            )
            .disabled(!LogLevelFilter::Warning.is_available_for_kernel_level(kernel_log_level)),
            ModeOption::new(
                "error",
                rust_i18n::t!("activity.logs.level_error").into_owned(),
            )
            .disabled(!LogLevelFilter::Error.is_available_for_kernel_level(kernel_log_level)),
        ],
    )
    .size(ControlSize::ExtraSmall)
    .track(false)
    .selected(level_filter.id_str())
    .on_change(move |selected, _, cx| {
        let next = LogLevelFilter::from_id_str(selected.as_ref());
        let _ = level_view.update(cx, |this, cx| {
            this.set_log_level_filter(next, cx);
        });
    });

    let meta_strip = div()
        .flex_none()
        .w_full()
        .px(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(meta_left)
        .child(level_group);

    let collapsible_search = render_collapsible_search_bar(
        "activity-logs-search",
        rust_i18n::t!("activity.logs.search_label").into_owned(),
        rust_i18n::t!("activity.logs.clear_search").into_owned(),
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
        .child(meta_strip)
        .child(collapsible_search);

    // 2. Borderless 24px monospace log stream on surface_container_lowest
    let stream_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(220.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                EmptyCanvas::new(rust_i18n::t!("activity.logs.empty_title").into_owned())
                    .icon(symbol_icon(Symbol::TERMINAL).size(px(28.0))),
            )
            .into_any_element()
    } else if visible_count == 0 {
        let mut empty =
            EmptyCanvas::new(rust_i18n::t!("activity.logs.search_empty_title").into_owned())
                .icon(symbol_icon(Symbol::SEARCH).size(px(28.0)));
        if has_filters {
            let clear_view = cx.weak_entity();
            empty = empty.action(
                Button::tonal(
                    "activity-logs-empty-clear",
                    rust_i18n::t!("activity.logs.clear_search").into_owned(),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = clear_view.update(cx, |this, cx| {
                        this.set_logs_query("", window, cx);
                        this.set_log_level_filter(LogLevelFilter::All, cx);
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
        let source = Arc::clone(&source_logs);
        let indices = filtered_indices;
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_commands = view.commands.clone();
        let copy_tooltip: SharedString = rust_i18n::t!("activity.logs.copy_tooltip")
            .into_owned()
            .into();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .py(px(8.0))
            .on_scroll(cx.listener(|this, _, _, cx| {
                let live = this.store.read(cx).activity().logs.clone();
                let top = this.logs_state.current_scroll_top_px();
                if this.logs_state.sync_scroll_offset(top, &live) {
                    cx.notify();
                }
            }))
            .child(
                uniform_list("activity-logs-list", visible_count, move |range, _, _| {
                    let source_len = source.len();
                    range
                        .map(|ix| {
                            let src_idx = indices
                                .as_ref()
                                .map_or_else(|| source_len.saturating_sub(1 + ix), |v| v[ix]);
                            render_log_row(
                                ix,
                                src_idx,
                                &source,
                                &row_tokens,
                                &row_mono,
                                &row_commands,
                                &copy_tooltip,
                            )
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.logs_state.list_scroll)
                .size_full(),
            )
            .child(Scrollbar::vertical(
                "activity-logs-scrollbar",
                &view.logs_state.list_scroll,
            ))
            .into_any_element()
    };

    let new_logs_banner: Option<AnyElement> = (is_paused && pending_new_count > 0).then(|| {
        let resume_view = cx.weak_entity();
        div()
            .absolute()
            .top(px(10.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                Button::filled(
                    "activity-logs-new-banner",
                    rust_i18n::t!("activity.logs.new_logs_banner", count = pending_new_count)
                        .into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .leading_icon(symbol_icon(Symbol::ARROW_UPWARD))
                .on_activate(move |_, cx| {
                    let _ = resume_view.update(cx, |this, cx| {
                        this.jump_logs_to_top_and_resume(cx);
                    });
                }),
            )
            .into_any_element()
    });

    let mut data_surface = div()
        .relative()
        .flex_1()
        .min_h(px(240.0))
        .w_full()
        .rounded(px(24.0))
        .bg(tokens.surface_container_low)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(stream_body);
    if let Some(banner) = new_logs_banner {
        data_surface = data_surface.child(banner);
    }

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
        "activity-logs-search-toggle",
        "activity-logs-search-toggle-tip",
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

    let pause_view = cx.weak_entity();
    let pause_btn = render_dock_icon_button(
        "activity-logs-pause",
        "activity-logs-pause-tip",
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
                this.toggle_logs_pause(cx);
            });
        },
    );

    let clear_view = cx.weak_entity();
    let clear_btn = render_dock_icon_button(
        "activity-logs-clear",
        "activity-logs-clear-tip",
        rust_i18n::t!("activity.logs.clear_btn").into_owned(),
        Symbol::DELETE_SWEEP,
        false,
        true,
        total_count == 0 && live_is_empty,
        move |_, cx| {
            let _ = clear_view.update(cx, |this, cx| {
                this.clear_logs(cx);
            });
        },
    );

    let export_view = cx.weak_entity();
    let export_btn = render_dock_icon_button(
        "activity-logs-export",
        "activity-logs-export-tip",
        rust_i18n::t!("activity.logs.export_btn").into_owned(),
        Symbol::DOWNLOAD,
        false,
        false,
        false,
        move |window, cx| {
            let _ = export_view.update(cx, |this, cx| {
                this.export_logs_text(window, cx);
            });
        },
    );

    let open_dir_view = cx.weak_entity();
    let open_dir_btn = render_dock_icon_button(
        "activity-logs-open-dir",
        "activity-logs-open-dir-tip",
        rust_i18n::t!("activity.logs.open_dir_btn").into_owned(),
        Symbol::FOLDER_OPEN,
        false,
        false,
        false,
        move |window, cx| {
            let _ = open_dir_view.update(cx, |this, cx| {
                this.open_logs_directory(window, cx);
            });
        },
    );

    let list_base_scroll = view.logs_state.list_scroll.0.borrow().base_handle.clone();
    let dock = FloatingActionDock::new(
        "activity-logs-dock",
        rust_i18n::t!("activity.tab.logs").into_owned(),
    )
    .bottom_offset(px(20.0))
    .track_scroll(&list_base_scroll)
    .scroll_state(&view.logs_state.dock_scroll_state)
    .scroll_behavior(dock_scroll_behavior())
    .child(search_toggle_btn)
    .child(DockDivider::new())
    .child(pause_btn)
    .child(clear_btn)
    .child(export_btn)
    .child(open_dir_btn)
    .into_any_element();

    (body, dock)
}

fn render_log_row(
    ix: usize,
    src_idx: usize,
    source: &Arc<VecDeque<LogEntry>>,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    commands: &CommandDispatcher,
    copy_tooltip: &SharedString,
) -> AnyElement {
    let entry = &source[src_idx];
    let (pill_bg, pill_fg) = level_pill_colors(entry.level, tokens);
    let ts_text = format_unix_time_hms_ms(entry.timestamp_unix_ms as i64);
    let level_tag = log_level_tag(entry.level);
    let hover_bg = tokens.surface_container;

    let row_source = Arc::clone(source);
    let row_cmd = commands.clone();

    let btn_source = Arc::clone(source);
    let btn_cmd = commands.clone();
    let copy_btn = render_row_icon_button(
        format!("activity-log-copy-{ix}"),
        format!("activity-log-copy-{ix}-tip"),
        copy_tooltip.clone(),
        Symbol::CONTENT_COPY,
        false,
        move |_, cx| {
            if let Some(entry) = btn_source.get(src_idx) {
                copy_log_to_clipboard(entry, &btn_cmd, cx);
            }
        },
    );

    div()
        .w_full()
        .h(px(LOG_ROW_HEIGHT_PX))
        .px(px(8.0))
        .py(px(2.0))
        .child(
            div()
                .id(("activity-log-row", ix))
                .size_full()
                .px(px(12.0))
                .rounded(px(12.0))
                .hover(move |style| style.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .on_click(move |_, _, cx| {
                    if let Some(entry) = row_source.get(src_idx) {
                        copy_log_to_clipboard(entry, &row_cmd, cx);
                    }
                })
                .child(
                    div()
                        .w(px(92.0))
                        .flex_none()
                        .font_family(mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(tokens.on_surface_variant)
                        .child(ts_text),
                )
                .child(
                    div()
                        .w(px(64.0))
                        .flex_none()
                        .py(px(3.0))
                        .rounded_full()
                        .bg(pill_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Text::label_medium(level_tag)
                                .emphasized(true)
                                .color_override(pill_fg),
                        ),
                )
                .child(
                    div()
                        .id(("activity-log-payload-wrap", ix))
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            SelectableText::body_small(
                                ("activity-log-payload", ix),
                                entry.payload.clone(),
                            )
                            .wrap(false)
                            .color_override(tokens.on_surface),
                        ),
                )
                .child(
                    div()
                        .id(("activity-log-actions", ix))
                        .flex_none()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(copy_btn),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(level: LogLevel, payload: &str, ts: u64) -> LogEntry {
        LogEntry {
            level,
            payload: payload.into(),
            timestamp_unix_ms: ts,
        }
    }

    #[test]
    fn filter_logs_reverses_order_and_filters_by_level_and_keyword() {
        let entries = vec![
            log(LogLevel::Debug, "dialing 1.1.1.1", 1_000),
            log(LogLevel::Info, "matched DOMAIN github.com", 2_000),
            log(LogLevel::Warning, "DNS timeout for example.org", 3_000),
            log(LogLevel::Error, "dial tcp github.com:443 failed", 4_000),
        ];

        // Newest-first ordering when unfiltered
        let all = filter_logs(&entries, LogLevelFilter::All, "");
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].timestamp_unix_ms, 4_000);
        assert_eq!(all[3].timestamp_unix_ms, 1_000);

        // Threshold (`>=`) level filter: Warning includes Warning + Error
        let warns = filter_logs(&entries, LogLevelFilter::Warning, "");
        assert_eq!(warns.len(), 2);
        assert_eq!(warns[0].level, LogLevel::Error);
        assert_eq!(warns[1].level, LogLevel::Warning);

        // Threshold (`>=`) level filter: Error includes only Error
        let errs = filter_logs(&entries, LogLevelFilter::Error, "");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].level, LogLevel::Error);

        // Keyword filter across levels
        let github = filter_logs(&entries, LogLevelFilter::All, "GITHUB");
        assert_eq!(github.len(), 2);
        assert_eq!(github[0].level, LogLevel::Error);
        assert_eq!(github[1].level, LogLevel::Info);

        // Combined `>=` level + keyword: Info includes Info + Error matching "github"
        let github_info = filter_logs(&entries, LogLevelFilter::Info, "github");
        assert_eq!(github_info.len(), 2);
        assert_eq!(github_info[0].timestamp_unix_ms, 4_000);
        assert_eq!(github_info[1].timestamp_unix_ms, 2_000);

        // Availability relative to kernel log_level
        assert!(LogLevelFilter::All.is_available_for_kernel_level(LogLevel::Warning));
        assert!(!LogLevelFilter::Debug.is_available_for_kernel_level(LogLevel::Warning));
        assert!(!LogLevelFilter::Info.is_available_for_kernel_level(LogLevel::Warning));
        assert!(LogLevelFilter::Warning.is_available_for_kernel_level(LogLevel::Warning));
        assert!(LogLevelFilter::Error.is_available_for_kernel_level(LogLevel::Warning));

        // Pending new matching log count after pause anchor
        let live: VecDeque<LogEntry> = entries.into_iter().collect();
        let anchor = (2_000_u64, "matched DOMAIN github.com".to_owned());
        assert_eq!(
            count_new_matching_logs(&live, Some(&anchor), LogLevelFilter::Warning, "", None),
            2
        );
        assert_eq!(
            count_new_matching_logs(
                &live,
                Some(&anchor),
                LogLevelFilter::Warning,
                "github",
                None
            ),
            1
        );
    }

    #[test]
    fn format_log_copy_line_formats_level_prefix() {
        let entry = log(LogLevel::Error, "connection reset by peer", 123);
        assert_eq!(
            format_log_copy_line(&entry),
            "[ERROR] connection reset by peer"
        );
    }
}
