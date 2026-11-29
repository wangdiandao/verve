//! Logs tab: virtualized reverse-chronological monospace log stream with severity level filter,
//! keyword search, pause buffer freeze, clear dispatch, and one-click clipboard copy.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, ClipboardItem, Context, Entity, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder, px,
    uniform_list,
};
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, ControlSize,
    IconButton, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{LogEntry, LogLevel};
use verve_ui_kit::{EmptyState, ThemeTokens, format_unix_time_hms_ms};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;

use super::{ActivityView, mono_font_family};

const LOG_ROW_HEIGHT_PX: f32 = 32.0;

/// Severity level filter for the live kernel log stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogLevelFilter {
    /// Show log lines of all severity levels.
    #[default]
    All,
    /// Show only `Debug` lines.
    Debug,
    /// Show only `Info` lines.
    Info,
    /// Show only `Warning` lines.
    Warning,
    /// Show only `Error` lines.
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

    /// Returns `true` when `level` passes this filter.
    pub const fn matches(self, level: LogLevel) -> bool {
        match self {
            Self::All => true,
            Self::Debug => matches!(level, LogLevel::Debug),
            Self::Info => matches!(level, LogLevel::Info),
            Self::Warning => matches!(level, LogLevel::Warning),
            Self::Error => matches!(level, LogLevel::Error),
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
    }
}

/// Formats `entry` as `[LEVEL] payload` for clipboard copy.
pub fn format_log_copy_line(entry: &LogEntry) -> String {
    format!("[{}] {}", log_level_tag(entry.level), entry.payload)
}

/// Filters `logs` by severity level and case-insensitive substring query on `payload`,
/// returning entries in reverse chronological order (newest first).
pub fn filter_logs(logs: &[LogEntry], level_filter: LogLevelFilter, query: &str) -> Vec<LogEntry> {
    let needle = query.trim().to_lowercase();
    logs.iter()
        .rev()
        .filter(|entry| {
            if !level_filter.matches(entry.level) {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            entry.payload.to_lowercase().contains(&needle)
        })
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
        LogLevel::Info => (tokens.primary_container, tokens.on_primary_container),
        LogLevel::Debug => (tokens.surface_container_high, tokens.on_surface_variant),
    }
}

/// Scoped UI state owned by [`ActivityView`] for the Logs tab.
pub(crate) struct LogsTabState {
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    level_filter: LogLevelFilter,
    paused_logs: Option<Vec<LogEntry>>,
    list_scroll: UniformListScrollHandle,
}

impl LogsTabState {
    pub(crate) fn new() -> Self {
        Self {
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            level_filter: LogLevelFilter::All,
            paused_logs: None,
            list_scroll: UniformListScrollHandle::new(),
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

    pub(crate) fn set_level_filter(&mut self, filter: LogLevelFilter) {
        self.level_filter = filter;
    }

    pub(crate) fn toggle_pause(&mut self, live_logs: &[LogEntry]) {
        if self.paused_logs.is_some() {
            self.paused_logs = None;
        } else {
            self.paused_logs = Some(live_logs.to_vec());
        }
    }

    pub(crate) fn clear_paused_buffer(&mut self) {
        if let Some(buf) = &mut self.paused_logs {
            buf.clear();
        }
    }

    pub(crate) fn visible_logs(&self, live_logs: &[LogEntry]) -> Vec<LogEntry> {
        let source = self.paused_logs.as_deref().unwrap_or(live_logs);
        filter_logs(source, self.level_filter, &self.search_query)
    }

    pub(crate) fn source_len(&self, live_logs: &[LogEntry]) -> usize {
        self.paused_logs.as_deref().unwrap_or(live_logs).len()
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
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }
}

/// Renders the full Logs tab (level filter, keyword search, pause/resume, clear,
/// and virtualized monospace reverse-chronological log stream).
pub(crate) fn render_logs_tab(
    view: &mut ActivityView,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut Context<ActivityView>,
) -> AnyElement {
    let search_state = view.logs_state.ensure_search_state(window, cx);
    let mono_font = mono_font_family(cx);
    let live_logs: Vec<LogEntry> = view
        .store
        .read(cx)
        .activity()
        .logs
        .iter()
        .cloned()
        .collect();
    let total_count = view.logs_state.source_len(&live_logs);
    let filtered = Arc::new(view.logs_state.visible_logs(&live_logs));
    let visible_count = filtered.len();
    let level_filter = view.logs_state.level_filter();
    let is_paused = view.logs_state.is_paused();

    let level_view = cx.weak_entity();
    let level_group = ButtonGroup::connected(
        "activity-logs-level",
        rust_i18n::t!("activity.logs.level_label").into_owned(),
        [
            ButtonGroupItem::new("all", rust_i18n::t!("activity.logs.level_all").into_owned()),
            ButtonGroupItem::new(
                "debug",
                rust_i18n::t!("activity.logs.level_debug").into_owned(),
            ),
            ButtonGroupItem::new(
                "info",
                rust_i18n::t!("activity.logs.level_info").into_owned(),
            ),
            ButtonGroupItem::new(
                "warning",
                rust_i18n::t!("activity.logs.level_warning").into_owned(),
            ),
            ButtonGroupItem::new(
                "error",
                rust_i18n::t!("activity.logs.level_error").into_owned(),
            ),
        ],
    )
    .selection(
        ButtonGroupSelection::SingleRequired,
        [level_filter.id_str().into()],
    )
    .on_change(move |selected, _, cx| {
        if let Some(first) = selected.first() {
            let next = LogLevelFilter::from_id_str(first.as_ref());
            let _ = level_view.update(cx, |this, cx| {
                this.set_log_level_filter(next, cx);
            });
        }
    });

    let search_field = div().flex_1().min_w(px(180.0)).max_w(px(340.0)).child(
        TextField::outlined(
            "activity-logs-search",
            rust_i18n::t!("activity.logs.search_label").into_owned(),
            &search_state,
        )
        .show_label(false)
        .leading(symbol_icon(Symbol::SEARCH))
        .clearable(true)
        .clear_label(rust_i18n::t!("activity.logs.clear_search").into_owned())
        .min_height(px(40.0)),
    );

    let pause_view = cx.weak_entity();
    let pause_btn = Button::new(
        "activity-logs-pause",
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
            this.toggle_logs_pause(cx);
        });
    });

    let clear_view = cx.weak_entity();
    let clear_btn = Button::new(
        "activity-logs-clear",
        rust_i18n::t!("activity.logs.clear_btn").into_owned(),
    )
    .variant(ButtonVariant::Outlined)
    .leading_icon(symbol_icon(Symbol::DELETE_SWEEP))
    .disabled(total_count == 0 && live_logs.is_empty())
    .on_activate(move |_, cx| {
        let _ = clear_view.update(cx, |this, cx| {
            this.clear_logs(cx);
        });
    });

    let toolbar = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(level_group)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(search_field)
                .child(pause_btn)
                .child(clear_btn),
        );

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

    let summary_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(count_text),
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
        });

    let stream_body: AnyElement = if total_count == 0 {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(
                rust_i18n::t!("activity.logs.empty_title").into_owned(),
                "",
            ))
            .into_any_element()
    } else if filtered.is_empty() {
        div()
            .flex_1()
            .min_h(px(200.0))
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(
                rust_i18n::t!("activity.logs.search_empty_title").into_owned(),
                "",
            ))
            .into_any_element()
    } else {
        let items = Arc::clone(&filtered);
        let row_tokens = *tokens;
        let row_mono = mono_font;
        let row_commands = view.commands.clone();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                uniform_list("activity-logs-list", items.len(), move |range, _, _| {
                    range
                        .map(|ix| {
                            render_log_row(ix, &items[ix], &row_tokens, &row_mono, &row_commands)
                        })
                        .collect::<Vec<AnyElement>>()
                })
                .track_scroll(&view.logs_state.list_scroll)
                .size_full(),
            )
            .into_any_element()
    };

    let stream_card = div()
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
        .child(stream_body);

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(toolbar)
        .child(summary_row)
        .child(stream_card)
        .into_any_element()
}

fn render_log_row(
    ix: usize,
    entry: &LogEntry,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    commands: &CommandDispatcher,
) -> AnyElement {
    let (pill_bg, pill_fg) = level_pill_colors(entry.level, tokens);
    let ts_text = format_unix_time_hms_ms(entry.timestamp_unix_ms as i64);
    let level_tag = log_level_tag(entry.level);
    let hover_bg = tokens.surface_container;

    let row_entry = entry.clone();
    let row_cmd = commands.clone();

    let btn_entry = entry.clone();
    let btn_cmd = commands.clone();
    let copy_btn = IconButton::new(
        SharedString::from(format!("activity-log-copy-{ix}")),
        rust_i18n::t!("activity.logs.copy_tooltip").into_owned(),
        symbol_icon(Symbol::CONTENT_COPY),
    )
    .size(ControlSize::ExtraSmall)
    .on_activate(move |_, cx| {
        copy_log_to_clipboard(&btn_entry, &btn_cmd, cx);
    });

    div()
        .id(("activity-log-row", ix))
        .w_full()
        .h(px(LOG_ROW_HEIGHT_PX))
        .px(px(12.0))
        .border_b_1()
        .border_color(tokens.outline_variant)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .on_click(move |_, _, cx| {
            copy_log_to_clipboard(&row_entry, &row_cmd, cx);
        })
        .child(
            div()
                .w(px(88.0))
                .flex_none()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(ts_text),
        )
        .child(
            div()
                .w(px(58.0))
                .flex_none()
                .py(px(1.0))
                .rounded_full()
                .bg(pill_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pill_fg)
                .child(level_tag),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(mono_font.clone())
                .text_xs()
                .text_color(tokens.on_surface)
                .child(entry.payload.clone()),
        )
        .child(
            div()
                .id(("activity-log-actions", ix))
                .flex_none()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(copy_btn),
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

        // Level filter
        let warns = filter_logs(&entries, LogLevelFilter::Warning, "");
        assert_eq!(warns.len(), 1);
        assert_eq!(warns[0].level, LogLevel::Warning);

        // Keyword filter across levels
        let github = filter_logs(&entries, LogLevelFilter::All, "GITHUB");
        assert_eq!(github.len(), 2);
        assert_eq!(github[0].level, LogLevel::Error);
        assert_eq!(github[1].level, LogLevel::Info);

        // Combined level + keyword
        let github_info = filter_logs(&entries, LogLevelFilter::Info, "github");
        assert_eq!(github_info.len(), 1);
        assert_eq!(github_info[0].timestamp_unix_ms, 2_000);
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
