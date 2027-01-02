//! Activity feature slice: Concept C ("Editorial Sanctuary") Connections / Rules / Logs
//! views with strict RAII on-demand [`UiTelemetryLease`] management, borderless tonal
//! virtualized data surfaces, contextual bottom [`verve_ui_kit::FloatingActionDock`], and floating side sheets.

pub mod connections;
mod fragments;
pub mod logs;
pub mod quick_rules_manage_sheet;
mod rule_preview;
pub mod rules;
mod usage;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Global, InteractiveElement,
    IntoElement, KeyBinding, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, div, px,
};
use gpui_material::theme::{CornerShape, MotionKind, MotionSpeed};
use gpui_material::{
    Chip, ChipColors, ChipStateColors, ControlShapes, ControlSize, IconButton, IconButtonVariant,
    SearchBar, SearchStyle, SemanticTone, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ConnectionInfo, LogEntry, RuleEntry, TelemetryKind};
use verve_core::{ClosedConnectionInfo, DomainKind, TrafficBucket};
use verve_ui_kit::{
    ModeButtonGroup, ModeOption, SharedAxisTransition, ThemeTokens, ToolbarExitDirection,
    ToolbarScrollBehavior, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore, UiTelemetryLease};
use crate::shell::ShellHandle;
use crate::shell::nav::{symbol_icon, symbol_icon_state};

pub use connections::{
    ConnectionDetailSheet, ConnectionSortColumn, ConnectionsViewMode, ProtocolFilter,
    QuickRuleCandidate, QuickRuleSheet, SortDirection, StatsSortColumn,
    build_quick_rule_candidates, build_quick_rule_candidates_from_bucket,
    build_quick_rule_candidates_from_domain_bucket,
    build_quick_rule_candidates_from_process_bucket, extract_domain_suffix,
    filter_and_sort_connections,
};
pub use logs::{LogLevelFilter, filter_logs, format_log_copy_line, log_level_tag};
pub use quick_rules_manage_sheet::{
    MANUAL_QUICK_RULE_TYPES, QuickRulesManageSheet, format_manual_quick_rule,
};
pub use rules::{
    RuleProvidersSheet, collect_rule_target_buckets, filter_rules, filter_rules_with_target,
    format_rule_line,
};

/// Zero-allocation ASCII case-insensitive substring matcher with Unicode fallback only when
/// `needle_lower_non_ascii` is `Some(...)`.
#[inline]
pub(crate) fn contains_ignore_case(
    haystack: &str,
    needle_trimmed: &str,
    needle_lower_non_ascii: Option<&str>,
) -> bool {
    if needle_trimmed.is_empty() {
        return true;
    }
    if let Some(lower_needle) = needle_lower_non_ascii {
        return haystack.to_lowercase().contains(lower_needle);
    }
    let needle_bytes = needle_trimmed.as_bytes();
    let hay_bytes = haystack.as_bytes();
    if needle_bytes.len() > hay_bytes.len() {
        return false;
    }
    hay_bytes
        .windows(needle_bytes.len())
        .any(|window| window.eq_ignore_ascii_case(needle_bytes))
}

/// Prepares a trimmed needle and optional lowercased Unicode fallback string once per query.
#[inline]
pub(crate) fn prepare_search_needle(query: &str) -> (&str, Option<String>) {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.is_ascii() {
        (trimmed, None)
    } else {
        (trimmed, Some(trimmed.to_lowercase()))
    }
}

/// Zero-allocation case-insensitive string comparator with an ASCII fast path.
#[inline]
pub(crate) fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// Key context attached to the root [`ActivityView`] container for scoped shortcuts (`Ctrl/Cmd+F`).
pub const ACTIVITY_KEY_CONTEXT: &str = "VerveActivity";

const ACTIVITY_SEARCH_PREDICATE: &str = "VerveActivity && !HotkeyRecorder";

gpui::actions!(
    verve_activity,
    [
        /// Opens and focuses the active Activity tab's inline search bar (`Ctrl+F` / `Cmd+F`).
        OpenActivitySearch,
    ]
);

struct ActivityShortcutsBound;
impl Global for ActivityShortcutsBound {}

fn bind_activity_shortcuts(cx: &mut App) {
    if cx.has_global::<ActivityShortcutsBound>() {
        return;
    }
    cx.set_global(ActivityShortcutsBound);

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut bindings = vec![KeyBinding::new(
        "ctrl-f",
        OpenActivitySearch,
        Some(ACTIVITY_SEARCH_PREDICATE),
    )];

    #[cfg(target_os = "macos")]
    bindings.push(KeyBinding::new(
        "cmd-f",
        OpenActivitySearch,
        Some(ACTIVITY_SEARCH_PREDICATE),
    ));

    cx.bind_keys(bindings);
}

pub(crate) fn dock_scroll_behavior() -> ToolbarScrollBehavior {
    ToolbarScrollBehavior {
        exit_direction: Some(ToolbarExitDirection::Bottom),
        ..Default::default()
    }
}

/// Renders a full-width native [`SearchBar::inline`] inside a smooth two-way [`gpui_base::Collapsible`]
/// above an Activity data surface, matching the Proxies search experience with `0fps` idle rest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_collapsible_search_bar(
    id: &'static str,
    label: String,
    clear_label: String,
    open: bool,
    state: &Entity<TextFieldState>,
    tokens: &ThemeTokens,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let theme = gpui_material::current_material_theme(window, cx);
    let spec = theme
        .motion
        .spec(MotionKind::Spatial, MotionSpeed::Fast, cx.reduce_motion());
    let base_id = ElementId::from(id);
    let motion = gpui_material::foundation::animate_with_status(
        (base_id.clone(), "motion"),
        if open { 1.0 } else { 0.0 },
        spec,
        window,
        cx,
    );

    let focused = state
        .read(cx)
        .presentation()
        .focus_handle()
        .is_focused(window);
    let search_bar = SearchBar::inline(id, label, state)
        .clear_button(true)
        .style(SearchStyle {
            container: Some(if focused {
                tokens.surface_container_highest
            } else {
                tokens.surface_container_high
            }),
            ..Default::default()
        })
        .leading(
            div()
                .text_color(if focused {
                    tokens.primary
                } else {
                    tokens.on_surface_variant
                })
                .child(symbol_icon(Symbol::SEARCH).size(px(18.0))),
        )
        .clear_label(clear_label);

    let mut collapsible = gpui_base::Collapsible::new()
        .w_full()
        .flex_none()
        .open(open)
        .content(div().w_full().pt(px(10.0)).child(search_bar));
    if motion.is_running() {
        collapsible = collapsible.reveal((base_id, "reveal"), motion.value);
    }
    collapsible.into_any_element()
}

/// Renders an icon-only dock button wrapped in a Material 3 Plain [`Tooltip`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_dock_icon_button(
    id: &'static str,
    tooltip_id: &'static str,
    label: String,
    symbol: Symbol,
    active: bool,
    danger: bool,
    disabled: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut btn = IconButton::new(id, label.clone(), symbol_icon_state(symbol, active))
        .size(ControlSize::Small)
        .variant(if active {
            IconButtonVariant::FilledTonal
        } else {
            IconButtonVariant::Standard
        })
        .disabled(disabled)
        .on_activate(on_activate);
    if danger {
        btn = btn.tone(SemanticTone::Danger);
    }
    Tooltip::plain(tooltip_id, btn, label).into_any_element()
}

/// Renders a borderless Concept C tonal filter [`Chip`] (`pill` resting -> `14px` selected)
/// with `surface_container_low` idle fill and `secondary_container` selected fill.
pub(crate) fn tonal_filter_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    tokens: &ThemeTokens,
) -> Chip {
    Chip::filter(id, label)
        .tonal(true)
        .selected(selected)
        .shapes(ControlShapes {
            resting: Some(CornerShape::Full),
            pressed: Some(CornerShape::Radii([12.0; 4])),
            checked: Some(CornerShape::Radii([14.0; 4])),
        })
        .colors(ChipColors {
            enabled: ChipStateColors {
                container: Some(tokens.surface_container_low),
                label: Some(tokens.on_surface),
                leading: Some(tokens.on_surface_variant),
                trailing: Some(tokens.on_surface_variant),
                ..Default::default()
            },
            selected: ChipStateColors {
                container: Some(tokens.secondary_container),
                label: Some(tokens.on_secondary_container),
                leading: Some(tokens.on_secondary_container),
                trailing: Some(tokens.on_secondary_container),
                ..Default::default()
            },
            ..Default::default()
        })
}

/// Renders an icon-only inline row action button wrapped in a Material 3 Plain [`Tooltip`].
pub(crate) fn render_row_icon_button(
    id: impl Into<SharedString>,
    tooltip_id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    symbol: Symbol,
    danger: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    let mut btn = IconButton::new(id.into(), label.clone(), symbol_icon(symbol))
        .size(ControlSize::ExtraSmall)
        .variant(IconButtonVariant::Standard)
        .on_activate(on_activate);
    if danger {
        btn = btn.tone(SemanticTone::Danger);
    }
    Tooltip::plain(tooltip_id.into(), btn, label).into_any_element()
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

    /// Returns the ordered index (`0..=2`) for directional Shared-Axis X transitions.
    pub const fn tab_index(self) -> i8 {
        match self {
            Self::Connections => 0,
            Self::Rules => 1,
            Self::Logs => 2,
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
    focus_handle: FocusHandle,
    active_tab: ActivityTab,
    tab_scroll: gpui::ScrollHandle,
    tab_transition_dir: i8,
    tab_transition_gen: u64,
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
        bind_activity_shortcuts(cx);
        let focus_handle = cx.focus_handle();
        let initial_lease = Some(store.read(cx).acquire_telemetry(TelemetryKind::Connections));
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Activity
                    | DomainKind::Proxies
                    | DomainKind::Runtime
                    | DomainKind::Settings
            ) {
                cx.notify();
            }
        });

        let connections_state = connections::ConnectionsTabState::new(cx);
        let rules_state = rules::RulesTabState::new(cx);
        let logs_state = logs::LogsTabState::new(cx);

        Self {
            store,
            commands,
            shell,
            focus_handle,
            active_tab: ActivityTab::Connections,
            tab_scroll: gpui::ScrollHandle::new(),
            tab_transition_dir: 0,
            tab_transition_gen: 0,
            active_lease: initial_lease,
            connections_state,
            rules_state,
            logs_state,
            _store_sub: store_sub,
        }
    }

    /// Returns the root [`FocusHandle`] for this [`ActivityView`].
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Returns `true` when the active tab's inline search bar is expanded or has an active query.
    pub fn is_search_open(&self) -> bool {
        match self.active_tab {
            ActivityTab::Connections => self.connections_state.is_search_open(),
            ActivityTab::Rules => self.rules_state.is_search_open(),
            ActivityTab::Logs => self.logs_state.is_search_open(),
        }
    }

    /// Opens and focuses the active tab's inline search bar (also bound to `Ctrl+F` / `Cmd+F`).
    pub fn open_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_tab {
            ActivityTab::Connections => self.connections_state.open_search(window, cx),
            ActivityTab::Rules => self.rules_state.open_search(window, cx),
            ActivityTab::Logs => self.logs_state.open_search(window, cx),
        }
        cx.notify();
    }

    /// Toggles visibility of the active tab's inline search bar, clearing any active query on close.
    pub fn toggle_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_tab {
            ActivityTab::Connections => self.connections_state.toggle_search(window, cx),
            ActivityTab::Rules => self.rules_state.toggle_search(window, cx),
            ActivityTab::Logs => self.logs_state.toggle_search(window, cx),
        }
        cx.notify();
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
        self.tab_transition_dir = (next.tab_index() - self.active_tab.tab_index()).signum();
        self.tab_transition_gen = self.tab_transition_gen.wrapping_add(1);
        self.active_tab = next;
        self.tab_scroll = gpui::ScrollHandle::new();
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

    /// Returns the active `(StatsSortColumn, SortDirection)` on aggregated traffic views.
    pub fn stats_sort(&self) -> (StatsSortColumn, SortDirection) {
        self.connections_state.stats_sort()
    }

    /// Activates or toggles sort direction for `column` on aggregated traffic views.
    pub fn toggle_stats_sort(&mut self, column: StatsSortColumn, cx: &mut Context<Self>) {
        self.connections_state.toggle_stats_sort(column);
        cx.notify();
    }

    /// Returns the active [`ConnectionsViewMode`] (`Active`, `ByProcess`, `ByDomain`, or `Closed`).
    pub fn connections_view_mode(&self) -> ConnectionsViewMode {
        self.connections_state.view_mode()
    }

    /// Switches between [`ConnectionsViewMode`] variants without dropping the Connections lease.
    pub fn set_connections_view_mode(&mut self, mode: ConnectionsViewMode, cx: &mut Context<Self>) {
        if self.connections_state.view_mode() != mode {
            self.connections_state.set_view_mode(mode);
            cx.notify();
        }
    }

    /// Drills down from an aggregated process/domain row into matching individual connections,
    /// preferring [`ConnectionsViewMode::Active`] and falling back to [`ConnectionsViewMode::Closed`]
    /// when only closed connections match `query`.
    pub fn drill_down_to_connections(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = query.trim();
        let target_mode = {
            let activity = self.store.read(cx).activity();
            if trimmed.is_empty()
                || connections::ConnectionsTabState::has_matching_active_connection(
                    &activity.connections,
                    trimmed,
                )
            {
                ConnectionsViewMode::Active
            } else if connections::ConnectionsTabState::has_matching_closed_connection(
                &activity.closed_connections,
                trimmed,
            ) {
                ConnectionsViewMode::Closed
            } else {
                ConnectionsViewMode::Active
            }
        };
        self.connections_state.set_view_mode(target_mode);
        self.connections_state
            .set_protocol_filter(ProtocolFilter::All);
        self.connections_state.set_query(trimmed, window, cx);
        cx.notify();
    }

    /// Resets session-scoped connection traffic statistics in `verve-core` and emits a toast.
    pub fn reset_connection_stats(&mut self, cx: &mut Context<Self>) {
        self.connections_state.clear_paused_stats();
        self.commands.reset_connection_stats();
        self.commands
            .notify_info(rust_i18n::t!("activity.connections.reset_stats_toast").into_owned());
        cx.notify();
    }

    /// Clears the bounded closed connection history ring buffer in `verve-core`.
    pub fn clear_closed_connections(&self) {
        self.commands.clear_closed_connections();
    }

    /// Returns `true` when live Connections updates are currently paused.
    pub fn is_connections_paused(&self) -> bool {
        self.connections_state.is_paused()
    }

    /// Toggles the Connections pause freeze, snapshotting current rows & stats in O(1) via `Arc::clone`.
    pub fn toggle_connections_pause(&mut self, cx: &mut Context<Self>) {
        let (conns, stats, generation) = {
            let activity = self.store.read(cx).activity();
            (
                activity.connections.clone(),
                activity.connection_stats.clone(),
                activity.connection_generation,
            )
        };
        self.connections_state
            .toggle_pause(conns, stats, generation);
        cx.notify();
    }

    /// Returns the currently visible filtered & sorted traffic buckets for `ByProcess` / `ByDomain`.
    pub fn visible_traffic_buckets(&self, cx: &App) -> Vec<TrafficBucket> {
        let live = &self.store.read(cx).activity().connection_stats;
        let unknown = rust_i18n::t!("activity.connections.unknown_process").into_owned();
        self.connections_state.visible_stats_buckets(live, &unknown)
    }

    /// Returns the number of times the aggregated traffic stats index cache has been rebuilt.
    pub fn stats_cache_rebuilds(&self) -> usize {
        self.connections_state.stats_cache_rebuilds()
    }

    /// Returns the currently visible filtered & sorted active connections (respecting pause state).
    pub fn visible_connections(&self, cx: &App) -> Vec<ConnectionInfo> {
        let live = &self.store.read(cx).activity().connections;
        self.connections_state
            .visible_connections(live, connections::current_unix_ms())
    }

    /// Returns the currently visible filtered & sorted closed connections.
    pub fn visible_closed_connections(&self, cx: &App) -> Vec<ClosedConnectionInfo> {
        let closed = &self.store.read(cx).activity().closed_connections;
        self.connections_state.visible_closed_connections(closed)
    }

    /// Returns the number of times the Connections filter/sort index cache has been rebuilt.
    pub fn connections_cache_rebuilds(&self) -> usize {
        self.connections_state.cache_rebuilds()
    }

    /// Closes a single active connection by ID.
    pub fn close_connection(&self, id: impl Into<String>) {
        self.commands.close_connection(Some(id.into()));
    }

    /// Freezes the selected range before opening the disconnect confirmation.
    pub fn confirm_close_all_connections(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connections_view_mode() != ConnectionsViewMode::Active {
            return;
        }
        let selection = self
            .connections_state
            .selection(self.store.read(cx).activity());
        connections::open_close_all_confirm(
            selection,
            self.commands.clone(),
            &self.shell,
            window,
            cx,
        );
    }

    /// Opens the `440px` [`ConnectionDetailSheet`] for an active `conn`.
    pub fn open_connection_detail(
        &self,
        conn: ConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConnectionDetailSheet> {
        connections::open_connection_detail_sheet(conn, None, self, window, cx)
    }

    /// Opens the read-only `440px` [`ConnectionDetailSheet`] for a closed connection record.
    pub fn open_closed_connection_detail(
        &self,
        closed: ClosedConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConnectionDetailSheet> {
        connections::open_connection_detail_sheet(
            closed.info,
            Some(closed.closed_unix_ms),
            self,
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

    /// Opens the `420px` [`QuickRuleSheet`] pre-filled with candidates derived from an aggregated
    /// process or domain [`TrafficBucket`].
    pub fn open_quick_rule_sheet_from_bucket(
        &self,
        view_mode: ConnectionsViewMode,
        bucket: &TrafficBucket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickRuleSheet> {
        let candidates = build_quick_rule_candidates_from_bucket(view_mode, bucket);
        connections::open_quick_rule_sheet_from_candidates(
            candidates,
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

    /// Returns the active Rules target-policy filter, if any.
    pub fn rules_target_filter(&self) -> Option<&str> {
        self.rules_state.target_filter()
    }

    /// Updates the Rules target-policy filter (`None` shows all rules).
    pub fn set_rules_target_filter(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        if self.rules_state.set_target_filter(target, cx) {
            cx.notify();
        }
    }

    /// Returns the filtered rules paired with their 1-based original indices.
    pub fn visible_rules(&self, cx: &App) -> Vec<(usize, RuleEntry)> {
        self.rules_state
            .visible_rules(&self.store.read(cx).activity().rules)
    }

    /// Returns the number of times the Rules filter index cache has been rebuilt.
    pub fn rules_cache_rebuilds(&self) -> usize {
        self.rules_state.cache_rebuilds()
    }

    /// Copies `rule` to the clipboard and emits an informational toast.
    pub fn copy_rule(&self, rule: &RuleEntry, cx: &mut App) {
        rules::copy_rule_to_clipboard(rule, &self.commands, cx);
    }

    /// Navigates to the Proxies route and focuses/highlights `group_name` if it matches a
    /// non-hidden proxy group in `ProxiesSlice`.
    pub fn jump_to_proxy_group(
        &self,
        group_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let trimmed = group_name.trim();
        let exists = self
            .store
            .read(cx)
            .proxies()
            .groups
            .iter()
            .any(|g| !g.hidden && g.name == trimmed);
        if !exists {
            return false;
        }
        self.shell.navigate_to_proxy_group(trimmed, window, cx);
        true
    }

    /// Opens the `460px` [`QuickRulesManageSheet`] in the shell's side sheet host.
    pub fn open_quick_rules_manage_sheet(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickRulesManageSheet> {
        quick_rules_manage_sheet::open_quick_rules_manage_sheet(
            self.store.clone(),
            self.commands.clone(),
            &self.shell,
            window,
            cx,
        )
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

    /// Opens the `460px` [`RuleProvidersSheet`] highlighting `provider_name` when present.
    pub fn locate_rule_provider(
        &self,
        provider_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<RuleProvidersSheet>> {
        let trimmed = provider_name.trim();
        let exists = self
            .store
            .read(cx)
            .activity()
            .rule_providers
            .iter()
            .any(|p| p.name == trimmed);
        if !exists {
            return None;
        }
        Some(rules::open_rule_providers_sheet_focused(
            self.store.clone(),
            self.commands.clone(),
            &self.shell,
            Some(trimmed.to_owned()),
            window,
            cx,
        ))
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
            self.logs_state.set_level_filter(filter, cx);
            cx.notify();
        }
    }

    /// Returns `true` when the live log stream display is currently paused.
    pub fn is_logs_paused(&self) -> bool {
        self.logs_state.is_paused()
    }

    /// Returns `true` when the live log stream display is auto soft-paused due to scrolling down.
    pub fn is_logs_auto_paused(&self) -> bool {
        self.logs_state.is_auto_paused()
    }

    /// Returns how many new matching log lines have arrived since the log stream was paused.
    pub fn pending_new_logs_count(&self, cx: &App) -> usize {
        self.logs_state
            .pending_new_count(&self.store.read(cx).activity().logs)
    }

    /// Scrolls the log stream back to the newest top row and resumes live tailing.
    pub fn jump_logs_to_top_and_resume(&mut self, cx: &mut Context<Self>) {
        self.logs_state.jump_to_top_and_resume();
        cx.notify();
    }

    /// Synchronizes auto soft-pause against an explicit vertical scroll-top offset in pixels.
    pub fn sync_logs_scroll_pause(&mut self, scroll_top_px: f32, cx: &mut Context<Self>) -> bool {
        let live = self.store.read(cx).activity().logs.clone();
        let changed = self
            .logs_state
            .set_scroll_top_and_sync(scroll_top_px, &live);
        if changed {
            cx.notify();
        }
        changed
    }

    /// Toggles the Logs pause freeze, snapshotting current entries in O(1) via `Arc::clone`.
    pub fn toggle_logs_pause(&mut self, cx: &mut Context<Self>) {
        let live = self.store.read(cx).activity().logs.clone();
        self.logs_state.toggle_pause(live);
        cx.notify();
    }

    /// Clears the kernel log buffer in `verve-core` and clears any paused local buffer.
    pub fn clear_logs(&mut self, cx: &mut Context<Self>) {
        self.logs_state.clear_paused_buffer();
        self.commands.clear_logs();
        cx.notify();
    }

    /// Exports filtered & sanitized in-memory kernel logs (WYSIWYG) to a timestamped `.txt` file
    /// inside the managed logs directory.
    pub fn export_logs_text(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let min_level = self.logs_state.level_filter().min_level();
        let query = (!self.logs_state.query().trim().is_empty())
            .then(|| self.logs_state.query().trim().to_owned());
        window
            .spawn(cx, async move |cx| {
                let result = async {
                    let dirs = commands.request_get_app_directories().await?;
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let dest = dirs.logs_dir.join(format!("verve-logs-{ts}.txt"));
                    let count = commands
                        .export_logs_text_filtered(dest.clone(), min_level, query)
                        .await?;
                    Ok::<(usize, PathBuf), verve_core::CoreError>((count, dest))
                }
                .await;

                let _ = cx.update(|_, _| match result {
                    Ok((count, dest)) => {
                        let path_display = dest.display().to_string();
                        commands.notify_info(
                            rust_i18n::t!(
                                "activity.logs.export_success_toast",
                                count = count,
                                path = path_display.as_str()
                            )
                            .into_owned(),
                        );
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                });
            })
            .detach();
    }

    /// Exports filtered & sanitized in-memory kernel logs (WYSIWYG) to an explicit destination file
    /// path and emits a toast.
    pub fn export_logs_text_to(
        &self,
        dest_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        let min_level = self.logs_state.level_filter().min_level();
        let query = (!self.logs_state.query().trim().is_empty())
            .then(|| self.logs_state.query().trim().to_owned());
        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .export_logs_text_filtered(dest_path.clone(), min_level, query)
                    .await;
                let _ = cx.update(|_, _| match result {
                    Ok(count) => {
                        let path_display = dest_path.display().to_string();
                        commands.notify_info(
                            rust_i18n::t!(
                                "activity.logs.export_success_toast",
                                count = count,
                                path = path_display.as_str()
                            )
                            .into_owned(),
                        );
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                });
            })
            .detach();
    }

    /// Opens the managed application logs directory in the OS file manager.
    pub fn open_logs_directory(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |cx| {
                let dirs = commands.request_get_app_directories().await;
                let _ = cx.update(|_, _| match dirs {
                    Ok(dirs) => {
                        if let Err(err) = crate::shell::os_open::open_path_or_url(
                            &dirs.logs_dir.to_string_lossy(),
                        ) {
                            commands.notify_error(err.to_string());
                        }
                    }
                    Err(err) => commands.notify_core_error(&err),
                });
            })
            .detach();
    }

    /// Copies `entry` (`[LEVEL] payload`) to the clipboard and emits an informational toast.
    pub fn copy_log_entry(&self, entry: &LogEntry, cx: &mut App) {
        logs::copy_log_to_clipboard(entry, &self.commands, cx);
    }

    /// Returns the currently visible filtered logs in reverse chronological order.
    pub fn visible_logs(&self, cx: &App) -> Vec<LogEntry> {
        let live = &self.store.read(cx).activity().logs;
        self.logs_state.visible_logs(live)
    }

    /// Returns the number of times the Logs filter index cache has been rebuilt.
    pub fn logs_cache_rebuilds(&self) -> usize {
        self.logs_state.cache_rebuilds()
    }
}

// When alerts and an expanded search consume most of a short window, let the
// filters scroll with the table rather than pushing rows behind the dock.
fn tab_body(
    scroll: &gpui::ScrollHandle,
    header: impl IntoElement,
    data: impl IntoElement,
) -> AnyElement {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .id("activity-body")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(header)
                .child(data),
        )
        .child(gpui_material::Scrollbar::vertical(
            "activity-body-scrollbar",
            scroll,
        ))
        .into_any_element()
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let (conn_count, rules_count) = {
            let activity = self.store.read(cx).activity();
            (activity.connections.len(), activity.rules.len())
        };

        let active_tab = self.active_tab;
        let conn_label = if conn_count > 0 {
            format!(
                "{} · {}",
                rust_i18n::t!("activity.tab.connections"),
                conn_count
            )
        } else {
            rust_i18n::t!("activity.tab.connections").into_owned()
        };
        let rules_label = if rules_count > 0 {
            format!("{} · {}", rust_i18n::t!("activity.tab.rules"), rules_count)
        } else {
            rust_i18n::t!("activity.tab.rules").into_owned()
        };
        let logs_label = rust_i18n::t!("activity.tab.logs").into_owned();

        let view = cx.weak_entity();
        let switcher = ModeButtonGroup::new(
            "activity-tabs",
            rust_i18n::t!("activity.tabs_label").into_owned(),
            [
                ModeOption::new("connections", conn_label).icon(move || {
                    symbol_icon_state(Symbol::SWAP_HORIZ, active_tab == ActivityTab::Connections)
                        .size(px(16.0))
                }),
                ModeOption::new("rules", rules_label).icon(move || {
                    symbol_icon_state(Symbol::RULE, active_tab == ActivityTab::Rules).size(px(16.0))
                }),
                ModeOption::new("logs", logs_label).icon(move || {
                    symbol_icon_state(Symbol::TERMINAL, active_tab == ActivityTab::Logs)
                        .size(px(16.0))
                }),
            ],
        )
        .selected(active_tab.id_str())
        .size(ControlSize::Small)
        .on_change(move |selected, _, cx| {
            let next = ActivityTab::from_id_str(selected.as_ref());
            let _ = view.update(cx, |this, cx| this.switch_tab(next, cx));
        });

        let (body, floating_dock) = match self.active_tab {
            ActivityTab::Connections => {
                connections::render_connections_tab(self, &tokens, window, cx)
            }
            ActivityTab::Rules => rules::render_rules_tab(self, &tokens, window, cx),
            ActivityTab::Logs => logs::render_logs_tab(self, &tokens, window, cx),
        };

        let layout = verve_ui_kit::PageLayout::current(window, cx).wide();
        div()
            .id("activity-page")
            .key_context(ACTIVITY_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &OpenActivitySearch, window, cx| {
                this.open_active_search(window, cx);
            }))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(tokens.surface)
            .child(
                layout
                    .column()
                    .h_full()
                    .pt(layout.top())
                    .pb(px(96.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w_full()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .justify_center()
                            .child(switcher),
                    )
                    .child(
                        SharedAxisTransition::new(
                            ("activity-tab-transition", self.tab_transition_gen),
                            self.tab_transition_dir,
                        )
                        .distance(px(24.0))
                        .fill_parent(true)
                        .animate_on_mount(self.tab_transition_gen > 0)
                        .child(body),
                    ),
            )
            .child(floating_dock)
    }
}
