//! Overview feature slice — Concept C ("Editorial Sanctuary") Material 3 Expressive UI:
//! typographic Hero Moment on `surface` with `SoftBurstEmblem`, generous `108px` borderless
//! Wavy Activity Horizon, sculptural oversized `HeroTogglePill` takeover controls, inline
//! `ModeButtonGroup` + Terminal Proxy `EditorialSplitButton`, and 2-row `SegmentedGroup`
//! containment (`24px`/`4px`) with native `Collapsible` node quick-switching.

mod containment;
mod controls;
mod hero;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    ClipboardItem, Context, Entity, Hsla, InteractiveElement, IntoElement, ParentElement, Render,
    Role, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, CornerShape};
use gpui_material::{
    Banner, BannerColors, Button, ButtonVariant, Chip, ChipColors, ChipStateColors, ControlShapes,
    ControlSize, Scrollbar, SemanticTone, Text,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProxyGroup, ProxyGroupKind, ProxyMode, TelemetryKind};
use verve_core::{
    CoreError, DomainKind, ExitIpInfo, ExitIpRoute, ExitIpState, ProfilesSlice, ProxiesSlice,
    Revision, RuntimeSlice, ServiceControlAction, SettingsSlice, TelemetrySlice,
    TunUnavailableReason,
};
use verve_ui_kit::{
    ChartWindow, NormalizedTrafficSeries, PageCanvas, ThemeTokens, TrafficDataPoint,
    format_duration_hms, format_throughput_bps, normalize_series_from_iter, theme_tokens,
};

pub use crate::bridge::terminal_proxy::{
    DEFAULT_NO_PROXY, LOOPBACK_PROXY_HOST, TerminalShell, detect_primary_lan_ipv4,
    format_terminal_proxy_command, resolve_terminal_proxy_host, select_primary_lan_ipv4,
};
pub use crate::features::profile_metrics::{
    ProfileExpiryStatus, QuotaSummary, compute_quota_summary, resolve_profile_expiry,
};
pub use containment::{MAX_INLINE_QUICK_NODES, select_inline_quick_nodes};

use crate::bridge::proxy_groups::{GlobalModeSafetyIssue, global_mode_safety_issue};
use crate::bridge::{CommandDispatcher, DomainChanged, UiStore, UiTelemetryLease};
use crate::features::profile_metrics::current_unix_secs;
use crate::shell::ConfirmDialogSpec;
use crate::shell::nav::{RouteId, symbol_icon};
use crate::shell::sheet_host::ShellHandle;

/// Viewport width threshold (in logical pixels) at which Overview uses its wide desktop rhythm.
pub const TWO_COLUMN_BREAKPOINT_PX: f32 = 920.0;

pub(super) const DEFAULT_DELAY_TIMEOUT: Duration = Duration::from_secs(5);

/// Applies Concept C borderless tonal pill styling (pill resting shape -> `14px`
/// selected/pressed shape, tonal resting fill) to a `gpui_material::Chip`.
pub(super) fn style_editorial_chip(chip: Chip, tokens: &ThemeTokens, resting_bg: Hsla) -> Chip {
    chip.tonal(true)
        .shapes(ControlShapes {
            resting: Some(CornerShape::Full),
            pressed: Some(CornerShape::uniform(14.0)),
            checked: Some(CornerShape::uniform(14.0)),
        })
        .colors(ChipColors {
            enabled: ChipStateColors {
                container: Some(resting_bg),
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

/// Selects the primary visible proxy group for Overview quick-switching according to the active
/// routing mode (matching Clash Verge Rev semantics).
///
/// - [`ProxyMode::Direct`]: returns `None`.
/// - [`ProxyMode::Global`]: prefers `GLOBAL` (falling back to the first visible group if absent).
/// - [`ProxyMode::Rule`]: prefers the first visible non-`GLOBAL` [`ProxyGroupKind::Select`] group
///   in profile declaration order, falling back to the first visible non-`GLOBAL` group of any kind
///   (and finally a visible `GLOBAL` group if no other groups exist).
#[must_use]
pub fn select_primary_proxy_group(groups: &[ProxyGroup], mode: ProxyMode) -> Option<&ProxyGroup> {
    let visible = crate::bridge::proxy_groups::visible_groups_for_mode(groups, mode);
    visible
        .iter()
        .copied()
        .find(|g| g.kind == ProxyGroupKind::Select)
        .or_else(|| visible.into_iter().next())
}

/// Formats kernel uptime via [`format_duration_hms`], or `"--"` when the kernel is stopped.
#[must_use]
pub fn format_kernel_uptime(
    kernel_running: bool,
    started_at_unix_secs: Option<i64>,
    now_unix_secs: i64,
) -> String {
    if !kernel_running {
        return "--".to_owned();
    }
    match started_at_unix_secs {
        Some(started) => {
            let elapsed = now_unix_secs.saturating_sub(started).max(0) as u64;
            format_duration_hms(elapsed)
        }
        None => "--".to_owned(),
    }
}

/// Returns `true` when the Overview viewport width meets the wide desktop breakpoint.
#[must_use]
pub fn uses_two_column_layout(viewport_width_px: f32) -> bool {
    viewport_width_px >= TWO_COLUMN_BREAKPOINT_PX
}

/// Splits a formatted throughput string (e.g. `"16.8 MB/s"`, `"0 B/s"`) into its numeric value
/// and unit suffix for Material 3 Display/Headline typographic hierarchy.
#[must_use]
pub fn split_throughput_value_unit(bps: u64) -> (String, String) {
    let formatted = format_throughput_bps(bps);
    match formatted.split_once(' ') {
        Some((value, unit)) => (value.to_owned(), unit.to_owned()),
        None => (formatted, String::new()),
    }
}

/// Cycles the active routing mode in `Rule -> Global -> Direct -> Rule` order.
#[must_use]
pub const fn next_proxy_mode(mode: ProxyMode) -> ProxyMode {
    match mode {
        ProxyMode::Rule => ProxyMode::Global,
        ProxyMode::Global => ProxyMode::Direct,
        ProxyMode::Direct => ProxyMode::Rule,
    }
}

pub(super) struct OverviewSnapshot<'a> {
    pub(super) runtime: &'a RuntimeSlice,
    pub(super) profiles: &'a ProfilesSlice,
    pub(super) proxies: &'a ProxiesSlice,
    pub(super) telemetry: &'a TelemetrySlice,
    pub(super) settings: &'a SettingsSlice,
    pub(super) tokens: &'a ThemeTokens,
    pub(super) now_unix_secs: i64,
}

/// Formats a full human-readable exit IP summary combining IP, country/city, and ISP.
#[must_use]
pub fn format_exit_ip_summary(info: &ExitIpInfo) -> String {
    let mut meta_parts: Vec<&str> = Vec::new();
    if let Some(country) = info
        .country
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta_parts.push(country);
    }
    if let Some(city) = info
        .city
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && meta_parts
            .last()
            .is_none_or(|prev| !prev.eq_ignore_ascii_case(city))
    {
        meta_parts.push(city);
    }
    if let Some(isp) = info.isp.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        meta_parts.push(isp);
    }

    if meta_parts.is_empty() {
        info.ip.clone()
    } else {
        format!("{} ({})", info.ip, meta_parts.join(" · "))
    }
}

/// Debounce delay before re-probing a stale exit IP result while Overview is mounted and visible.
const EXIT_IP_STALE_REPROBE_DEBOUNCE: Duration = Duration::from_millis(1500);

/// Returns `"IPv6"` or `"IPv4"` for an egress IP string.
#[must_use]
pub fn exit_ip_family_label(ip: &str) -> &'static str {
    let trimmed = ip.trim();
    match trimmed.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(_)) => "IPv6",
        Ok(std::net::IpAddr::V4(_)) => "IPv4",
        Err(_) if trimmed.contains(':') => "IPv6",
        Err(_) => "IPv4",
    }
}

/// Formats an IP address for compact inline display, applying middle ellipsis to long IPv6
/// addresses (`> 20` chars) so both prefix and suffix remain readable on a single row.
#[must_use]
pub fn format_exit_ip_display(ip: &str) -> String {
    let trimmed = ip.trim();
    if exit_ip_family_label(trimmed) == "IPv6" && trimmed.len() > 20 {
        let prefix = &trimmed[..10];
        let suffix = &trimmed[trimmed.len() - 8..];
        format!("{prefix}…{suffix}")
    } else {
        trimmed.to_owned()
    }
}

/// Returns the localized route label (`Proxy` / `Port Only` / `Direct`) for an [`ExitIpInfo`].
#[must_use]
pub fn format_exit_ip_route_label(info: &ExitIpInfo) -> String {
    let effective = match info.route {
        ExitIpRoute::Proxy => ExitIpRoute::Proxy,
        ExitIpRoute::PortOnly => ExitIpRoute::PortOnly,
        ExitIpRoute::Direct if info.via_proxy => ExitIpRoute::Proxy,
        ExitIpRoute::Direct => ExitIpRoute::Direct,
    };
    match effective {
        ExitIpRoute::Proxy => rust_i18n::t!("overview.status_bar.exit_ip_proxy").into_owned(),
        ExitIpRoute::PortOnly => {
            rust_i18n::t!("overview.status_bar.exit_ip_port_only").into_owned()
        }
        ExitIpRoute::Direct => rust_i18n::t!("overview.status_bar.exit_ip_direct").into_owned(),
    }
}

/// Formats a compact inline exit IP label (`IP · Country · City`, omitting verbose ISP/ASN)
/// with middle ellipsis for long IPv6 addresses so the Overview top status bar stays on a single row.
#[must_use]
pub fn format_exit_ip_compact(info: &ExitIpInfo) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    let ip = format_exit_ip_display(&info.ip);
    if !ip.is_empty() {
        parts.push(ip);
    }
    if let Some(country) = info
        .country
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(country.to_owned());
    }
    if let Some(city) = info
        .city
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && parts
            .last()
            .is_none_or(|prev| !prev.eq_ignore_ascii_case(city))
    {
        parts.push(city.to_owned());
    }
    parts.join(" · ")
}

/// Formats full exit IP geolocation and network metadata (`Country · Region · City · ISP · ASN`)
/// for the rich hover tooltip, deduplicating repeated fields.
#[must_use]
pub fn format_exit_ip_details(info: &ExitIpInfo) -> Option<String> {
    let mut parts: Vec<&str> = Vec::with_capacity(5);
    for candidate in [
        info.country.as_deref(),
        info.region.as_deref(),
        info.city.as_deref(),
        info.isp.as_deref(),
    ] {
        if let Some(val) = candidate.map(str::trim).filter(|s| !s.is_empty())
            && !parts.iter().any(|prev| prev.eq_ignore_ascii_case(val))
        {
            parts.push(val);
        }
    }
    if let Some(asn) = info.asn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let already_in_isp = info
            .isp
            .as_deref()
            .is_some_and(|isp| isp.to_ascii_lowercase().contains(&asn.to_ascii_lowercase()));
        if !already_in_isp && !parts.iter().any(|prev| prev.eq_ignore_ascii_case(asn)) {
            parts.push(asn);
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Editorial Sanctuary feature view for the Overview dashboard route.
pub struct OverviewView {
    store: Entity<UiStore>,
    pub(super) commands: CommandDispatcher,
    pub(super) shell: ShellHandle,
    pub(super) chart_window: ChartWindow,
    normalized_chart_cache: Option<(Revision, ChartWindow, Arc<NormalizedTrafficSeries>)>,
    pub(super) terminal_shell: TerminalShell,
    last_synced_terminal_shell: Option<String>,
    pub(super) terminal_use_lan: bool,
    pub(super) detected_lan_ip: Option<String>,
    pub(super) outbound_expanded: bool,
    scroll: ScrollHandle,
    pending_refresh_ids: HashSet<String>,
    pub(super) kernel_power_busy: bool,
    pub(super) kernel_restart_busy: bool,
    pub(super) sysproxy_toggling: bool,
    pub(super) tun_toggling: bool,
    pub(super) exit_ip_state: Option<ExitIpState>,
    pub(super) exit_ip_loading: bool,
    pub(super) exit_ip_error: Option<String>,
    exit_ip_reprobe_task: Option<Task<()>>,
    exit_ip_stale_reprobe_attempted: bool,
    _traffic_lease: UiTelemetryLease,
    _memory_lease: UiTelemetryLease,
    _store_sub: Subscription,
}

fn localize_runtime_exit_ip_error(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|detail| rust_i18n::t!("errors.core.exit_ip", detail = detail).into_owned())
}

impl OverviewView {
    /// Creates a new [`OverviewView`], acquiring scoped `Traffic` and `Memory` [`UiTelemetryLease`] guards.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let (
            traffic_lease,
            memory_lease,
            exit_ip_state,
            exit_ip_loading,
            exit_ip_error,
            persisted_terminal_shell,
        ) = {
            let store_ref = store.read(cx);
            let runtime = store_ref.runtime();
            let settings = store_ref.settings();
            (
                store_ref.acquire_telemetry(TelemetryKind::Traffic),
                store_ref.acquire_telemetry(TelemetryKind::Memory),
                runtime.exit_ip.clone(),
                runtime.exit_ip_loading,
                localize_runtime_exit_ip_error(runtime.exit_ip_error.as_deref()),
                settings.local.terminal_shell.clone(),
            )
        };
        let initial_terminal_shell =
            TerminalShell::resolve_preferred(persisted_terminal_shell.as_deref());
        let store_sub = cx.subscribe(&store, |this, _, ev: &DomainChanged, cx| {
            if ev.0 == DomainKind::Runtime {
                this.sync_exit_ip_from_runtime(cx);
            }
            if ev.0 == DomainKind::Settings {
                this.sync_terminal_shell_from_settings(cx);
            }
            if matches!(
                ev.0,
                DomainKind::Runtime
                    | DomainKind::Profiles
                    | DomainKind::Proxies
                    | DomainKind::Telemetry
                    | DomainKind::Settings
            ) {
                cx.notify();
            }
        });

        Self {
            store,
            commands,
            shell,
            chart_window: ChartWindow::OneMinute,
            normalized_chart_cache: None,
            terminal_shell: initial_terminal_shell,
            last_synced_terminal_shell: persisted_terminal_shell,
            terminal_use_lan: false,
            detected_lan_ip: detect_primary_lan_ipv4(),
            outbound_expanded: false,
            scroll: ScrollHandle::new(),
            pending_refresh_ids: HashSet::new(),
            kernel_power_busy: false,
            kernel_restart_busy: false,
            sysproxy_toggling: false,
            tun_toggling: false,
            exit_ip_state,
            exit_ip_loading,
            exit_ip_error,
            exit_ip_reprobe_task: None,
            exit_ip_stale_reprobe_attempted: false,
            _traffic_lease: traffic_lease,
            _memory_lease: memory_lease,
            _store_sub: store_sub,
        }
    }

    fn sync_terminal_shell_from_settings(&mut self, cx: &gpui::App) {
        let configured = self.store.read(cx).settings().local.terminal_shell.clone();
        if configured != self.last_synced_terminal_shell {
            self.last_synced_terminal_shell = configured.clone();
            self.terminal_shell = TerminalShell::resolve_preferred(configured.as_deref());
        }
    }

    fn sync_exit_ip_from_runtime(&mut self, cx: &gpui::App) {
        let runtime = self.store.read(cx).runtime();
        let prev_stale = self.exit_ip_state.as_ref().is_some_and(|s| s.stale);
        let prev_checked = self
            .exit_ip_state
            .as_ref()
            .map(|s| s.info.checked_at_unix_secs);
        self.exit_ip_state = runtime.exit_ip.clone();
        self.exit_ip_loading = runtime.exit_ip_loading;
        self.exit_ip_error = localize_runtime_exit_ip_error(runtime.exit_ip_error.as_deref());

        let now_stale = self.exit_ip_state.as_ref().is_some_and(|s| s.stale);
        let now_checked = self
            .exit_ip_state
            .as_ref()
            .map(|s| s.info.checked_at_unix_secs);
        if !now_stale {
            self.exit_ip_reprobe_task = None;
            self.exit_ip_stale_reprobe_attempted = false;
        } else if !prev_stale || now_checked != prev_checked {
            self.exit_ip_stale_reprobe_attempted = false;
        }
    }

    fn maybe_schedule_stale_exit_ip_reprobe(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.is_visible() {
            self.exit_ip_reprobe_task = None;
            return;
        }
        let is_stale = self.exit_ip_state.as_ref().is_some_and(|s| s.stale);
        if !is_stale
            || self.exit_ip_loading
            || self.exit_ip_error.is_some()
            || self.exit_ip_stale_reprobe_attempted
            || self.exit_ip_reprobe_task.is_some()
        {
            return;
        }

        let weak = cx.weak_entity();
        self.exit_ip_reprobe_task = Some(window.spawn(cx, async move |cx| {
            cx.background_executor()
                .timer(EXIT_IP_STALE_REPROBE_DEBOUNCE)
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.exit_ip_reprobe_task = None;
                    this.sync_exit_ip_from_runtime(cx);
                    if !window.is_visible()
                        || this.exit_ip_loading
                        || this.exit_ip_error.is_some()
                        || !this.exit_ip_state.as_ref().is_some_and(|s| s.stale)
                    {
                        return;
                    }
                    this.exit_ip_stale_reprobe_attempted = true;
                    this.refresh_exit_ip(window, cx);
                });
            });
        }));
    }

    /// Returns `true` while `profile_id` has an in-flight subscription refresh.
    #[must_use]
    pub fn is_profile_refreshing(&self, profile_id: &str, cx: &gpui::App) -> bool {
        self.is_profile_refreshing_in_slice(profile_id, self.store.read(cx).profiles())
    }

    pub(super) fn is_profile_refreshing_in_slice(
        &self,
        profile_id: &str,
        profiles: &ProfilesSlice,
    ) -> bool {
        self.pending_refresh_ids.contains(profile_id)
            || profiles.refreshing_profile_ids.contains(profile_id)
    }

    /// Refreshes remote profile `profile_id` asynchronously, suppressing duplicate triggers
    /// while a refresh for that profile is already in flight.
    ///
    /// Returns `false` if the profile is already refreshing.
    pub fn refresh_profile(
        &mut self,
        profile_id: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let profile_id = profile_id.into();
        if self.is_profile_refreshing_in_slice(&profile_id, self.store.read(cx).profiles()) {
            return false;
        }

        self.pending_refresh_ids.insert(profile_id.clone());
        cx.notify();

        let commands = self.commands.clone();
        let store = self.store.clone();
        let profile_name = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| profile_id.clone());
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_refresh_profile(profile_id.clone()).await;
                let _ = cx.update(|_, cx| {
                    store.update(cx, |s, cx| s.sync_from_snapshot(cx));
                    let _ = weak.update(cx, |this, cx| {
                        this.pending_refresh_ids.remove(&profile_id);
                        cx.notify();
                    });
                    match result {
                        Ok(_) => {
                            let not_modified = store
                                .read(cx)
                                .profiles()
                                .last_fetch_diagnostics
                                .get(&profile_id)
                                .is_some_and(|diag| diag.not_modified);
                            if not_modified {
                                commands.notify_info(
                                    rust_i18n::t!(
                                        "profiles.refresh_not_modified_toast",
                                        name = profile_name
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        Err(err) => {
                            commands.notify_core_error(&err);
                        }
                    }
                });
            })
            .detach();
        true
    }

    /// Returns `true` while a Start / Stop / Restart Kernel operation is in flight.
    #[must_use]
    pub const fn is_kernel_lifecycle_busy(&self) -> bool {
        self.kernel_power_busy || self.kernel_restart_busy
    }

    /// Returns `true` while a System Proxy toggle is in flight.
    #[must_use]
    pub const fn is_sysproxy_toggling(&self) -> bool {
        self.sysproxy_toggling
    }

    /// Returns `true` while a TUN mode toggle is in flight.
    #[must_use]
    pub const fn is_tun_toggling(&self) -> bool {
        self.tun_toggling
    }

    /// Starts or stops the proxy kernel with an in-flight guard against double-clicks.
    pub fn toggle_kernel_power(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.is_kernel_lifecycle_busy() {
            return false;
        }
        let was_running = self.store.read(cx).runtime().kernel_running;
        self.kernel_power_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res: Result<(), _> = if was_running {
                    commands.request_stop_kernel().await
                } else {
                    commands.request_start_kernel().await.map(|_| ())
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel_power_busy = false;
                        if let Err(err) = res {
                            this.commands.notify_core_error(&err);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Restarts the proxy kernel with an in-flight guard against double-clicks.
    pub fn restart_kernel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.is_kernel_lifecycle_busy() {
            return false;
        }
        self.kernel_restart_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_restart_kernel().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel_restart_busy = false;
                        if let Err(err) = res {
                            this.commands.notify_core_error(&err);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Toggles OS system proxy takeover with an in-flight guard and truthful error feedback.
    pub fn set_system_proxy(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.sysproxy_toggling {
            return false;
        }
        if enabled && !self.store.read(cx).runtime().kernel_running {
            self.commands
                .notify_error(rust_i18n::t!("overview.system_proxy.requires_kernel").into_owned());
            return false;
        }
        self.sysproxy_toggling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_system_proxy(enabled).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.sysproxy_toggling = false;
                        if let Err(err) = res {
                            this.commands.notify_core_error(&err);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Toggles TUN virtual interface capture with an in-flight guard and truthful error feedback.
    ///
    /// When enabling TUN fails because `verve-service` is missing or requires repair, opens a
    /// concise confirmation dialog that installs/repairs the privileged service and enables TUN
    /// in one flow.
    pub fn set_tun_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tun_toggling {
            return false;
        }
        if enabled && !self.store.read(cx).runtime().kernel_running {
            self.commands
                .notify_error(rust_i18n::t!("overview.tun.requires_kernel").into_owned());
            return false;
        }
        self.tun_toggling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_tun_enabled(enabled).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.tun_toggling = false;
                        if let Err(err) = res {
                            if enabled
                                && let CoreError::TunUnavailable(
                                    reason @ (TunUnavailableReason::ServiceNotInstalled
                                    | TunUnavailableReason::ServiceNeedsRepair),
                                ) = err
                            {
                                this.open_tun_service_confirm(reason, window, cx);
                            } else {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    fn open_tun_service_confirm(
        &self,
        reason: TunUnavailableReason,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title_key, desc_key, confirm_key) = match reason {
            TunUnavailableReason::ServiceNeedsRepair => (
                "overview.tun.repair_service_title",
                "overview.tun.repair_service_desc",
                "overview.tun.repair_service_confirm",
            ),
            _ => (
                "overview.tun.install_service_title",
                "overview.tun.install_service_desc",
                "overview.tun.install_service_confirm",
            ),
        };
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!(title_key).into_owned(),
            rust_i18n::t!(desc_key).into_owned(),
            rust_i18n::t!(confirm_key).into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.install_service_and_enable_tun(window, cx);
                });
            },
        );
        self.shell.open_confirm(spec, window, cx);
    }

    /// Runs privileged service install/repair followed by automatic TUN enablement.
    pub fn install_service_and_enable_tun(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tun_toggling {
            return false;
        }
        self.tun_toggling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::InstallAndEnableTun)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.tun_toggling = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("overview.tun.service_tun_enabled_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Returns the most recent on-demand egress IP lookup result, if checked.
    #[must_use]
    pub fn exit_ip(&self) -> Option<&ExitIpInfo> {
        self.exit_ip_state.as_ref().map(|state| &state.info)
    }

    /// Returns `true` when the cached egress IP result has been marked stale by a routing change.
    #[must_use]
    pub fn is_exit_ip_stale(&self) -> bool {
        self.exit_ip_state.as_ref().is_some_and(|state| state.stale)
    }

    /// Returns `true` while an on-demand egress IP lookup is in flight.
    #[must_use]
    pub const fn is_exit_ip_loading(&self) -> bool {
        self.exit_ip_loading
    }

    /// Returns the latest egress IP lookup error message, if the last probe failed.
    #[must_use]
    pub fn exit_ip_error(&self) -> Option<&str> {
        self.exit_ip_error.as_deref()
    }

    /// Copies the cached public egress IP to the clipboard and surfaces an info toast.
    pub fn copy_exit_ip(&self, cx: &mut Context<Self>) -> bool {
        let Some(state) = &self.exit_ip_state else {
            return false;
        };
        let ip = state.info.ip.trim();
        if ip.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(ip.to_owned()));
        self.commands
            .notify_info(rust_i18n::t!("overview.status_bar.exit_ip_copied", ip = ip).into_owned());
        true
    }

    /// Triggers an on-demand egress IP probe without any background polling.
    ///
    /// Returns `false` if a lookup is already in flight.
    pub fn refresh_exit_ip(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.exit_ip_loading || self.store.read(cx).runtime().exit_ip_loading {
            return false;
        }
        self.exit_ip_reprobe_task = None;
        self.exit_ip_loading = true;
        self.exit_ip_error = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.lookup_exit_ip().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.exit_ip_loading = false;
                        match result {
                            Ok(info) => {
                                let stale = this
                                    .store
                                    .read(cx)
                                    .runtime()
                                    .exit_ip
                                    .as_ref()
                                    .is_some_and(|s| s.stale);
                                this.exit_ip_state = Some(ExitIpState { info, stale });
                                this.exit_ip_error = None;
                                if !stale {
                                    this.exit_ip_stale_reprobe_attempted = false;
                                }
                            }
                            Err(err) => {
                                // Keep failure strictly inline on the chip (no duplicate toast).
                                this.exit_ip_error = Some(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Returns the currently selected shell for the terminal proxy command quick bar.
    #[must_use]
    pub const fn terminal_shell(&self) -> TerminalShell {
        self.terminal_shell
    }

    /// Switches the selected terminal shell, persists it to `local.toml` (`terminal_shell`) so
    /// Overview, Titlebar, Command Palette, and System Tray share the preference, and notifies
    /// GPUI to re-render.
    pub fn set_terminal_shell(&mut self, shell: TerminalShell, cx: &mut Context<Self>) {
        let canonical = Some(shell.id_str().to_owned());
        if self.terminal_shell != shell || self.last_synced_terminal_shell != canonical {
            self.terminal_shell = shell;
            self.commands.set_terminal_shell(canonical);
            cx.notify();
        }
    }

    /// Returns `true` when the terminal proxy command is toggled to use the host LAN IP
    /// (effective only when `allow_lan` is enabled and a LAN IP was detected).
    #[must_use]
    pub const fn terminal_use_lan(&self) -> bool {
        self.terminal_use_lan
    }

    /// Toggles between loopback (`127.0.0.1`) and LAN IP for the terminal proxy command.
    pub fn set_terminal_use_lan(&mut self, use_lan: bool, cx: &mut Context<Self>) {
        if self.terminal_use_lan != use_lan {
            self.terminal_use_lan = use_lan;
            cx.notify();
        }
    }

    /// Returns the detected non-loopback LAN IPv4 address, if any.
    #[must_use]
    pub fn detected_lan_ip(&self) -> Option<&str> {
        self.detected_lan_ip.as_deref()
    }

    /// Overrides the detected LAN IPv4 address (useful in headless tests or after network changes).
    pub fn set_detected_lan_ip(&mut self, lan_ip: Option<String>, cx: &mut Context<Self>) {
        if self.detected_lan_ip != lan_ip {
            self.detected_lan_ip = lan_ip;
            cx.notify();
        }
    }

    /// Returns the currently selected traffic chart time window.
    #[must_use]
    pub const fn chart_window(&self) -> ChartWindow {
        self.chart_window
    }

    /// Switches the traffic chart time window and triggers re-render.
    pub fn set_chart_window(&mut self, chart_window: ChartWindow, cx: &mut Context<Self>) {
        if self.chart_window != chart_window {
            self.chart_window = chart_window;
            cx.notify();
        }
    }

    /// Returns `true` when the Active Exit Node inline quick-switch selector is expanded.
    #[must_use]
    pub const fn is_outbound_expanded(&self) -> bool {
        self.outbound_expanded
    }

    /// Toggles expansion of the Active Exit Node inline quick-switch selector.
    pub fn toggle_outbound_expanded(&mut self, cx: &mut Context<Self>) {
        self.outbound_expanded = !self.outbound_expanded;
        cx.notify();
    }
    /// Returns a cached normalized series for `(telemetry.revision, self.chart_window)`,
    /// avoiding repeated history normalization on hover/toggle/sibling repaints between 1Hz ticks.
    fn normalized_traffic_series(
        &mut self,
        telemetry: &TelemetrySlice,
    ) -> Arc<NormalizedTrafficSeries> {
        if let Some((rev, window, cached)) = &self.normalized_chart_cache
            && *rev == telemetry.revision
            && *window == self.chart_window
        {
            return Arc::clone(cached);
        }
        let series = Arc::new(normalize_series_from_iter(
            telemetry.traffic_history.iter().map(|s| TrafficDataPoint {
                up_bps: s.up_bps,
                down_bps: s.down_bps,
            }),
            self.chart_window.sample_count(),
        ));
        self.normalized_chart_cache =
            Some((telemetry.revision, self.chart_window, Arc::clone(&series)));
        series
    }
}

impl Render for OverviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.maybe_schedule_stale_exit_ip_reprobe(window, cx);
        let tokens = theme_tokens(cx);
        let (runtime, profiles, proxies, telemetry, settings) = {
            let store = self.store.read(cx);
            (
                store.runtime().clone(),
                store.profiles().clone(),
                store.proxies().clone(),
                store.telemetry().clone(),
                store.settings().clone(),
            )
        };

        let chart_series = self.normalized_traffic_series(&telemetry);
        let now_unix_secs = current_unix_secs();
        let snapshot = OverviewSnapshot {
            runtime: &runtime,
            profiles: &profiles,
            proxies: &proxies,
            telemetry: &telemetry,
            settings: &settings,
            tokens: &tokens,
            now_unix_secs,
        };

        let global_direct_banner = global_mode_safety_issue(runtime.proxy_mode, &proxies.groups)
            .map(|issue| {
                let shell = self.shell.clone();
                let commands = self.commands.clone();
                let (tone, title_key, msg_key, icon_sym) = match issue {
                    GlobalModeSafetyIssue::Direct => (
                        SemanticTone::Warning,
                        "safety.global_direct.title",
                        "safety.global_direct.message",
                        Symbol::WARNING,
                    ),
                    GlobalModeSafetyIssue::Reject => (
                        SemanticTone::Danger,
                        "safety.global_reject.title",
                        "safety.global_reject.message",
                        Symbol::BLOCK,
                    ),
                };
                let choose_btn = Button::new(
                    "overview-global-direct-choose",
                    rust_i18n::t!("safety.global_direct.choose_proxy").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .tone(tone)
                .on_activate(move |window, cx| {
                    shell.navigate(RouteId::Proxies, window, cx);
                });
                let rule_btn = Button::new(
                    "overview-global-direct-rule",
                    rust_i18n::t!("safety.global_direct.switch_rule").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Outlined)
                .tone(tone)
                .on_activate(move |_, _| {
                    commands.set_proxy_mode(ProxyMode::Rule);
                });
                Banner::new(
                    "overview-global-direct-banner",
                    rust_i18n::t!(msg_key).into_owned(),
                )
                .title(rust_i18n::t!(title_key).into_owned())
                .tone(tone)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    border: Some(gpui::transparent_black()),
                    ..Default::default()
                })
                .icon(symbol_icon(icon_sym))
                .actions_content(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(choose_btn)
                        .child(rule_btn),
                )
            });

        let previous_revision_banner = runtime
            .running_previous_revision
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(|reason| {
                Banner::new(
                    "overview-previous-revision-banner",
                    rust_i18n::t!("safety.previous_revision.message", reason = reason).into_owned(),
                )
                .title(rust_i18n::t!("safety.previous_revision.title").into_owned())
                .tone(SemanticTone::Warning)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    border: Some(gpui::transparent_black()),
                    ..Default::default()
                })
                .icon(symbol_icon(Symbol::HISTORY))
            });

        // A separate privileged installation can need repair while direct mode is usable.
        let direct_start = runtime.service_needs_repair
            && !settings.local.service_mode_enabled
            && !settings.syncable.tun_enabled
            && !runtime.kernel_running
            && runtime.active_profile_id.is_some()
            && runtime.kernel_fault.is_none()
            && matches!(
                runtime.kernel_recovery,
                verve_core::KernelRecoveryState::Idle
            )
            && !matches!(
                runtime.geo_data,
                verve_core::GeoDataState::Downloading { .. }
            );
        let show_kernel_stopped_banner =
            direct_start || runtime.is_cleanly_stopped(settings.local.service_mode_enabled);
        let kernel_stopped_banner = show_kernel_stopped_banner.then(|| {
            let start_view = cx.weak_entity();
            let backend_busy = runtime.kernel_transition.is_busy();
            let start_busy = self.kernel_power_busy
                || matches!(
                    runtime.kernel_transition,
                    verve_core::KernelTransitionState::Starting
                );
            let start_btn = Button::filled(
                "overview-stopped-start-kernel",
                rust_i18n::t!("overview.start_kernel").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
            .loading(start_busy)
            .disabled((self.is_kernel_lifecycle_busy() || backend_busy) && !start_busy)
            .on_activate(move |window, cx| {
                let _ = start_view.update(cx, |this, cx| {
                    this.toggle_kernel_power(window, cx);
                });
            });
            let title = rust_i18n::t!("overview.kernel_stopped.title").into_owned();
            let row = div()
                .id("overview-kernel-stopped-banner")
                .role(Role::Status)
                .aria_label(title.clone())
                .w_full()
                .rounded(px(20.0))
                .bg(tokens.surface_container_low)
                .px(px(18.0))
                .py(px(12.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .text_color(tokens.primary)
                        .child(symbol_icon(Symbol::POWER_SETTINGS_NEW).size(px(20.0)))
                        .child(
                            Text::title_small(title)
                                .emphasized(true)
                                .color(ColorRole::OnSurface),
                        ),
                )
                .child(start_btn);
            #[cfg(any(test, feature = "test-support"))]
            let row = {
                use gpui_base::TestSupportExt as _;
                row.test_support()
            };
            row
        });

        let hero_section = self.render_hero_moment(&snapshot, chart_series, window, cx);
        let takeover_controls = self.render_takeover_controls(&snapshot, cx);
        let controls_strip = self.render_controls_strip(&snapshot, window, cx);
        let containment_list = self.render_containment_list(&snapshot, cx);

        let canvas = PageCanvas::new()
            .padding_top(px(8.0))
            .bottom_clearance(px(40.0))
            .gap(px(12.0))
            .when_some(kernel_stopped_banner, |page, banner| page.child(banner))
            .when_some(previous_revision_banner, |page, banner| page.child(banner))
            .when_some(global_direct_banner, |page, banner| page.child(banner));
        let canvas = if runtime.active_profile_id.is_none() && profiles.active_profile_id.is_none()
        {
            canvas
                .child(containment_list)
                .child(hero_section)
                .child(takeover_controls)
                .child(controls_strip)
        } else {
            canvas
                .child(hero_section)
                .child(takeover_controls)
                .child(controls_strip)
                .child(containment_list)
        };

        div()
            .id("overview-page")
            .relative()
            .size_full()
            .child(
                div()
                    .id("overview-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(canvas),
            )
            .child(Scrollbar::vertical("overview-scrollbar", &self.scroll))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_primary_proxy_group_preferring_visible_select() {
        let hidden_select = ProxyGroup {
            name: "Hidden".into(),
            kind: ProxyGroupKind::Select,
            now: Some("hk-01".into()),
            fixed: None,
            all: vec!["hk-01".into()],
            hidden: true,
            test_url: None,
        };
        let url_test = ProxyGroup {
            name: "Auto".into(),
            kind: ProxyGroupKind::UrlTest,
            now: Some("sg-01".into()),
            fixed: None,
            all: vec!["sg-01".into()],
            hidden: false,
            test_url: None,
        };
        let visible_select = ProxyGroup {
            name: "Proxy".into(),
            kind: ProxyGroupKind::Select,
            now: Some("hk-01".into()),
            fixed: None,
            all: vec!["hk-01".into(), "jp-01".into()],
            hidden: false,
            test_url: None,
        };

        let global_select = ProxyGroup {
            name: "GLOBAL".into(),
            kind: ProxyGroupKind::Select,
            now: Some("Proxy".into()),
            fixed: None,
            all: vec!["Proxy".into(), "DIRECT".into()],
            hidden: false,
            test_url: None,
        };

        let mixed = [
            hidden_select.clone(),
            url_test.clone(),
            visible_select.clone(),
            global_select.clone(),
        ];
        let picked = select_primary_proxy_group(&mixed, ProxyMode::Rule);
        assert_eq!(picked.map(|g| g.name.as_str()), Some("Proxy"));
        assert_eq!(
            select_primary_proxy_group(&mixed, ProxyMode::Global).map(|g| g.name.as_str()),
            Some("GLOBAL")
        );
        assert!(select_primary_proxy_group(&mixed, ProxyMode::Direct).is_none());

        let non_select = [hidden_select.clone(), url_test, global_select];
        let fallback = select_primary_proxy_group(&non_select, ProxyMode::Rule);
        assert_eq!(fallback.map(|g| g.name.as_str()), Some("Auto"));

        let only_hidden = [hidden_select];
        assert!(select_primary_proxy_group(&only_hidden, ProxyMode::Rule).is_none());
        assert!(select_primary_proxy_group(&[], ProxyMode::Rule).is_none());
    }

    #[test]
    fn formats_kernel_uptime_and_responsive_breakpoint() {
        assert_eq!(format_kernel_uptime(false, Some(1_000), 1_252), "--");
        assert_eq!(format_kernel_uptime(true, None, 1_252), "--");
        assert_eq!(format_kernel_uptime(true, Some(1_000), 1_252), "00:04:12");
        assert_eq!(format_kernel_uptime(true, Some(2_000), 1_500), "00:00:00");

        assert!(uses_two_column_layout(1080.0));
        assert!(uses_two_column_layout(920.0));
        assert!(!uses_two_column_layout(919.9));
        assert!(!uses_two_column_layout(760.0));
    }

    #[test]
    fn splits_throughput_and_cycles_proxy_modes() {
        assert_eq!(
            split_throughput_value_unit(0),
            ("0".to_owned(), "B/s".to_owned())
        );
        assert_eq!(
            split_throughput_value_unit(1_572_864),
            ("1.5".to_owned(), "MB/s".to_owned())
        );
        assert_eq!(next_proxy_mode(ProxyMode::Rule), ProxyMode::Global);
        assert_eq!(next_proxy_mode(ProxyMode::Global), ProxyMode::Direct);
        assert_eq!(next_proxy_mode(ProxyMode::Direct), ProxyMode::Rule);
    }

    #[test]
    fn formats_compact_and_detailed_exit_ip_metadata() {
        let info = ExitIpInfo {
            ip: "103.151.173.219".into(),
            country: Some("Japan".into()),
            region: Some("Tokyo".into()),
            city: Some("Tokyo".into()),
            isp: Some("IKUUU NETWORK LTD".into()),
            asn: Some("AS13335".into()),
            via_proxy: true,
            route: ExitIpRoute::Proxy,
            checked_at_unix_secs: 1_760_000_000,
        };
        assert_eq!(
            format_exit_ip_compact(&info),
            "103.151.173.219 · Japan · Tokyo"
        );
        assert_eq!(exit_ip_family_label(&info.ip), "IPv4");
        assert_eq!(
            format_exit_ip_details(&info).as_deref(),
            Some("Japan · Tokyo · IKUUU NETWORK LTD · AS13335")
        );

        let ip_only = ExitIpInfo {
            ip: "203.0.113.42".into(),
            country: None,
            region: None,
            city: None,
            isp: None,
            asn: None,
            via_proxy: false,
            route: ExitIpRoute::Direct,
            checked_at_unix_secs: 1_760_000_000,
        };
        assert_eq!(format_exit_ip_compact(&ip_only), "203.0.113.42");
        assert_eq!(format_exit_ip_details(&ip_only), None);

        let embedded_asn = ExitIpInfo {
            ip: "1.1.1.1".into(),
            country: Some("Singapore".into()),
            region: Some("Singapore".into()),
            city: Some("Singapore".into()),
            isp: Some("AS13335 Cloudflare, Inc.".into()),
            asn: Some("AS13335".into()),
            via_proxy: true,
            route: ExitIpRoute::PortOnly,
            checked_at_unix_secs: 1_760_000_000,
        };
        assert_eq!(format_exit_ip_compact(&embedded_asn), "1.1.1.1 · Singapore");
        assert_eq!(
            format_exit_ip_details(&embedded_asn).as_deref(),
            Some("Singapore · AS13335 Cloudflare, Inc.")
        );

        let ipv6 = ExitIpInfo {
            ip: "2001:0db8:85a3:0000:0000:8a2e:0370:7334".into(),
            country: Some("Germany".into()),
            region: None,
            city: Some("Frankfurt".into()),
            isp: None,
            asn: None,
            via_proxy: true,
            route: ExitIpRoute::Proxy,
            checked_at_unix_secs: 1_760_000_000,
        };
        assert_eq!(exit_ip_family_label(&ipv6.ip), "IPv6");
        assert_eq!(format_exit_ip_display(&ipv6.ip), "2001:0db8:…370:7334");
        assert_eq!(
            format_exit_ip_compact(&ipv6),
            "2001:0db8:…370:7334 · Germany · Frankfurt"
        );
    }
}
