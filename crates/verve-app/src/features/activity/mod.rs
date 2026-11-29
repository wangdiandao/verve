//! Activity feature slice: scoped Connections / Rules / Logs tabs with strict RAII
//! on-demand [`UiTelemetryLease`] management, virtualized tables/lists, and scoped side sheets.

pub mod connections;
pub mod logs;
pub mod rules;

use std::sync::OnceLock;

use gpui::{
    App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Subscription, Window, div, px,
};
use gpui_base::TypographyTokens;
use gpui_material::{ButtonGroup, ButtonGroupItem, ButtonGroupSelection};
use verve_core::DomainKind;
use verve_core::kernel::{ConnectionInfo, LogEntry, RuleEntry, TelemetryKind};
use verve_ui_kit::theme_tokens;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore, UiTelemetryLease};
use crate::shell::ShellHandle;

pub use connections::{
    ConnectionDetailSheet, ConnectionSortColumn, ProtocolFilter, QuickRuleCandidate,
    QuickRuleSheet, SortDirection, build_quick_rule_candidates, extract_domain_suffix,
    filter_and_sort_connections,
};
pub use logs::{LogLevelFilter, filter_logs, format_log_copy_line, log_level_tag};
pub use rules::{RuleProvidersSheet, filter_rules, format_rule_line};

const SYSTEM_UI_FONT: &str = ".SystemUIFont";

const MONO_FONT_CANDIDATES: &[&str] = if cfg!(target_os = "macos") {
    &[
        "JetBrains Mono",
        "SF Mono",
        "Menlo",
        "Monaco",
        "Courier New",
    ]
} else if cfg!(target_os = "windows") {
    &["JetBrains Mono", "Cascadia Mono", "Consolas", "Courier New"]
} else {
    &[
        "JetBrains Mono",
        "Noto Sans Mono",
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Ubuntu Mono",
    ]
};

/// Resolves an installed monospace font family once per process, falling back safely to
/// `".SystemUIFont"` so GPUI text shaping never panics in minimal or headless environments.
pub(crate) fn mono_font_family(cx: &App) -> SharedString {
    static RESOLVED: OnceLock<SharedString> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let installed = cx.text_system().all_font_names();
            let base_default = TypographyTokens::default().mono;
            MONO_FONT_CANDIDATES
                .iter()
                .copied()
                .chain(std::iter::once(base_default.as_str()))
                .find(|candidate| installed.iter().any(|name| name == candidate))
                .unwrap_or(SYSTEM_UI_FONT)
                .to_owned()
                .into()
        })
        .clone()
}

/// Active sub-view within the Activity Center.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityTab {
    /// Live active connections table (holds `TelemetryKind::Connections`).
    #[default]
    Connections,
    /// Loaded routing rules and rule providers (holds NO telemetry stream lease).
    Rules,
    /// Live monospace kernel log stream (holds `TelemetryKind::Logs`).
    Logs,
}

impl ActivityTab {
    /// Returns the stable string identifier for UI segmented controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Connections => "connections",
            Self::Rules => "rules",
            Self::Logs => "logs",
        }
    }

    /// Parses an [`ActivityTab`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "rules" => Self::Rules,
            "logs" => Self::Logs,
            _ => Self::Connections,
        }
    }
}

/// Vertical feature view holding a strict RAII [`UiTelemetryLease`] solely for the active tab.
pub struct ActivityView {
    pub(crate) store: Entity<UiStore>,
    pub(crate) commands: CommandDispatcher,
    pub(crate) shell: ShellHandle,
    active_tab: ActivityTab,
    active_lease: Option<UiTelemetryLease>,
    pub(crate) connections_state: connections::ConnectionsTabState,
    pub(crate) rules_state: rules::RulesTabState,
    pub(crate) logs_state: logs::LogsTabState,
    _store_sub: Subscription,
}

impl ActivityView {
    /// Creates a new [`ActivityView`] mounted on [`ActivityTab::Connections`], acquiring
    /// a scoped [`TelemetryKind::Connections`] lease.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_lease = Some(store.read(cx).acquire_telemetry(TelemetryKind::Connections));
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
            shell,
            active_tab: ActivityTab::Connections,
            active_lease: initial_lease,
            connections_state: connections::ConnectionsTabState::new(),
            rules_state: rules::RulesTabState::new(),
            logs_state: logs::LogsTabState::new(),
            _store_sub: store_sub,
        }
    }

    /// Returns the currently active [`ActivityTab`].
    pub fn active_tab(&self) -> ActivityTab {
        self.active_tab
    }

    /// Switches to `next`, dropping the previous telemetry lease before acquiring the new one.
    pub fn switch_tab(&mut self, next: ActivityTab, cx: &mut Context<Self>) {
        if self.active_tab == next {
            return;
        }
        self.active_tab = next;
        // Drop previous lease before acquiring the new tab's lease.
        self.active_lease = None;
        match next {
            ActivityTab::Connections => {
                self.active_lease = Some(
                    self.store
                        .read(cx)
                        .acquire_telemetry(TelemetryKind::Connections),
                );
            }
            ActivityTab::Rules => {
                if self.store.read(cx).runtime().kernel_running {
                    self.commands.refresh_rules();
                }
            }
            ActivityTab::Logs => {
                self.active_lease =
                    Some(self.store.read(cx).acquire_telemetry(TelemetryKind::Logs));
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Connections tab controls
    // -------------------------------------------------------------------------

    /// Returns the current Connections keyword search query.
    pub fn connections_query(&self) -> &str {
        self.connections_state.query()
    }

    /// Updates the Connections keyword search query and synchronizes the text field state.
    pub fn set_connections_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connections_state.set_query(query, window, cx);
        cx.notify();
    }

    /// Returns the active [`ProtocolFilter`] on the Connections tab.
    pub fn protocol_filter(&self) -> ProtocolFilter {
        self.connections_state.protocol_filter()
    }

    /// Updates the [`ProtocolFilter`] on the Connections tab.
    pub fn set_protocol_filter(&mut self, filter: ProtocolFilter, cx: &mut Context<Self>) {
        if self.connections_state.protocol_filter() != filter {
            self.connections_state.set_protocol_filter(filter);
            cx.notify();
        }
    }

    /// Returns the active `(ConnectionSortColumn, SortDirection)` on the Connections tab.
    pub fn connection_sort(&self) -> (ConnectionSortColumn, SortDirection) {
        self.connections_state.sort()
    }

    /// Activates or toggles sort direction for `column`.
    pub fn toggle_connection_sort(&mut self, column: ConnectionSortColumn, cx: &mut Context<Self>) {
        self.connections_state.toggle_sort(column);
        cx.notify();
    }

    /// Returns `true` when live Connections updates are currently paused.
    pub fn is_connections_paused(&self) -> bool {
        self.connections_state.is_paused()
    }

    /// Toggles the Connections pause freeze, snapshotting current rows when pausing.
    pub fn toggle_connections_pause(&mut self, cx: &mut Context<Self>) {
        let live = self.store.read(cx).activity().connections.clone();
        self.connections_state.toggle_pause(&live);
        cx.notify();
    }

    /// Returns the currently visible filtered & sorted connections (respecting pause state).
    pub fn visible_connections(&self, cx: &App) -> Vec<ConnectionInfo> {
        let live = &self.store.read(cx).activity().connections;
        self.connections_state
            .visible_connections(live, connections::current_unix_ms())
    }

    /// Closes a single active connection by ID.
    pub fn close_connection(&self, id: impl Into<String>) {
        self.commands.close_connection(Some(id.into()));
    }

    /// Opens the destructive confirmation dialog to close all active connections.
    pub fn confirm_close_all_connections(&self, window: &mut Window, cx: &mut Context<Self>) {
        connections::open_close_all_confirm(self.commands.clone(), &self.shell, window, cx);
    }

    /// Opens the `440px` [`ConnectionDetailSheet`] for `conn`.
    pub fn open_connection_detail(
        &self,
        conn: ConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConnectionDetailSheet> {
        connections::open_connection_detail_sheet(
            conn,
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        )
    }

    /// Opens the `420px` [`QuickRuleSheet`] pre-filled from `conn`.
    pub fn open_quick_rule_sheet(
        &self,
        conn: ConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickRuleSheet> {
        connections::open_quick_rule_sheet(
            conn,
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        )
    }

    // -------------------------------------------------------------------------
    // Rules tab controls
    // -------------------------------------------------------------------------

    /// Returns the current Rules keyword search query.
    pub fn rules_query(&self) -> &str {
        self.rules_state.query()
    }

    /// Updates the Rules keyword search query and synchronizes the text field state.
    pub fn set_rules_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rules_state.set_query(query, window, cx);
        cx.notify();
    }

    /// Returns the filtered rules paired with their 1-based original indices.
    pub fn visible_rules(&self, cx: &App) -> Vec<(usize, RuleEntry)> {
        self.rules_state
            .visible_rules(&self.store.read(cx).activity().rules)
    }

    /// Copies `rule` to the clipboard and emits an informational toast.
    pub fn copy_rule(&self, rule: &RuleEntry, cx: &mut App) {
        rules::copy_rule_to_clipboard(rule, &self.commands, cx);
    }

    /// Opens the `460px` [`RuleProvidersSheet`] in the shell's side sheet host.
    pub fn open_rule_providers_sheet(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RuleProvidersSheet> {
        rules::open_rule_providers_sheet(
            self.store.clone(),
            self.commands.clone(),
            &self.shell,
            window,
            cx,
        )
    }

    // -------------------------------------------------------------------------
    // Logs tab controls
    // -------------------------------------------------------------------------

    /// Returns the current Logs keyword search query.
    pub fn logs_query(&self) -> &str {
        self.logs_state.query()
    }

    /// Updates the Logs keyword search query and synchronizes the text field state.
    pub fn set_logs_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.logs_state.set_query(query, window, cx);
        cx.notify();
    }

    /// Returns the active [`LogLevelFilter`] on the Logs tab.
    pub fn log_level_filter(&self) -> LogLevelFilter {
        self.logs_state.level_filter()
    }

    /// Updates the [`LogLevelFilter`] on the Logs tab.
    pub fn set_log_level_filter(&mut self, filter: LogLevelFilter, cx: &mut Context<Self>) {
        if self.logs_state.level_filter() != filter {
            self.logs_state.set_level_filter(filter);
            cx.notify();
        }
    }

    /// Returns `true` when the live log stream display is currently paused.
    pub fn is_logs_paused(&self) -> bool {
        self.logs_state.is_paused()
    }

    /// Toggles the Logs pause freeze, snapshotting current entries when pausing.
    pub fn toggle_logs_pause(&mut self, cx: &mut Context<Self>) {
        let live: Vec<LogEntry> = self
            .store
            .read(cx)
            .activity()
            .logs
            .iter()
            .cloned()
            .collect();
        self.logs_state.toggle_pause(&live);
        cx.notify();
    }

    /// Clears the kernel log buffer in `verve-core` and clears any paused local buffer.
    pub fn clear_logs(&mut self, cx: &mut Context<Self>) {
        self.logs_state.clear_paused_buffer();
        self.commands.clear_logs();
        cx.notify();
    }

    /// Copies `entry` (`[LEVEL] payload`) to the clipboard and emits an informational toast.
    pub fn copy_log_entry(&self, entry: &LogEntry, cx: &mut App) {
        logs::copy_log_to_clipboard(entry, &self.commands, cx);
    }

    /// Returns the currently visible filtered logs in reverse chronological order.
    pub fn visible_logs(&self, cx: &App) -> Vec<LogEntry> {
        let live: Vec<LogEntry> = self
            .store
            .read(cx)
            .activity()
            .logs
            .iter()
            .cloned()
            .collect();
        self.logs_state.visible_logs(&live)
    }
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let view = cx.weak_entity();
        let switcher = ButtonGroup::connected(
            "activity-tabs",
            rust_i18n::t!("activity.tabs_label").into_owned(),
            [
                ButtonGroupItem::new(
                    "connections",
                    rust_i18n::t!("activity.tab.connections").into_owned(),
                ),
                ButtonGroupItem::new("rules", rust_i18n::t!("activity.tab.rules").into_owned()),
                ButtonGroupItem::new("logs", rust_i18n::t!("activity.tab.logs").into_owned()),
            ],
        )
        .selection(
            ButtonGroupSelection::SingleRequired,
            [self.active_tab.id_str().into()],
        )
        .on_change(move |selected, _, cx| {
            if let Some(first) = selected.first() {
                let next = ActivityTab::from_id_str(first.as_ref());
                let _ = view.update(cx, |this, cx| this.switch_tab(next, cx));
            }
        });

        let header = div()
            .flex_none()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(rust_i18n::t!("activity.title").into_owned()),
            )
            .child(switcher);

        let body = match self.active_tab {
            ActivityTab::Connections => {
                connections::render_connections_tab(self, &tokens, window, cx)
            }
            ActivityTab::Rules => rules::render_rules_tab(self, &tokens, window, cx),
            ActivityTab::Logs => logs::render_logs_tab(self, &tokens, window, cx),
        };

        div()
            .id("activity-page")
            .size_full()
            .overflow_hidden()
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(header)
            .child(body)
    }
}
