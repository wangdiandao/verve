//! Main desktop application window root ([`AppShell`]).

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, FocusHandle, FontWeight, Global,
    InteractiveElement, IntoElement, ParentElement, Render, Styled, Subscription, WeakEntity,
    Window, WindowAppearance, WindowBounds, WindowOptions, div, img, px, size,
};
use gpui_material::theme::LogicalEdges;
use gpui_material::window_chrome::{
    CaptionButtonLabels, TitleBar, title_bar_window_options_with_height,
};
use gpui_material::{
    Banner, Button, ControlSize, Icon, IconButton, IconName, NavigationItem, NavigationItems,
    NavigationRail, NavigationRailColors, NavigationRailState, RailMode, Scaffold, SemanticTone,
    Snackbar, SnackbarHost, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{ConfigManager, LocalMachineConfig};
use verve_core::kernel::TelemetryKind;
use verve_core::{
    DomainKind, GeoDataState, KernelRecoveryState, RuntimeSlice, ServiceControlAction,
    ServiceStatus,
};
use verve_ui_kit::{
    AppearanceMode, ChartWindow, DEFAULT_SEED_ARGB, HealthIndicator, KernelHealthState,
    MiniSparkline, TrafficDataPoint, apply_theme, build_material_theme, format_bytes,
    format_throughput_bps, theme_tokens,
};

use crate::bridge::{
    CommandDispatcher, DomainChanged, ToastNotification, UiStore, UiTelemetryLease,
    coalesce_toast_backlog,
};
use crate::features::activity::ActivityView;
use crate::features::overview::OverviewView;
use crate::features::profiles::ProfilesView;
use crate::features::proxies::ProxiesView;
use crate::features::settings::{SettingsCategory, SettingsView};
use crate::shell::nav::{RouteId, route_registry, symbol_icon};
use crate::shell::sheet_host::{ConfirmDialogHost, ModalDialogHost, ShellHandle, SideSheetHost};
use crate::shell::shortcuts::{
    NavigateActivity, NavigateOverview, NavigateProfiles, NavigateProxies, NavigateSettings,
    SHELL_KEY_CONTEXT, ToggleSidebar, bind_shell_shortcuts,
};
use crate::shell::update_dialog::{
    AutoUpdatePromptedVersion, open_update_dialog, should_auto_prompt_update, verve_brand_icon,
};

const TITLE_BAR_HEIGHT_PX: f32 = 40.0;
const DEFAULT_WINDOW_WIDTH_PX: f32 = 1080.0;
const DEFAULT_WINDOW_HEIGHT_PX: f32 = 720.0;
const MIN_WINDOW_WIDTH_PX: f32 = 760.0;
const MIN_WINDOW_HEIGHT_PX: f32 = 520.0;
const MAX_WINDOW_WIDTH_PX: f32 = 3840.0;
const MAX_WINDOW_HEIGHT_PX: f32 = 2160.0;
/// Narrowest expanded rail width accepted by [`NavigationRail::expanded_width`] (`220..=360` px).
const SIDEBAR_EXPANDED_WIDTH_PX: f32 = 220.0;
/// `TypeRole::TitleMedium` line-height reserved by `NavigationRail`'s empty expanded title slot.
const RAIL_EMPTY_TITLE_OFFSET_PX: f32 = -24.0;

/// Global storing the application data directory so [`AppShell`] can persist window geometry
/// into `local.toml` on close without requiring backend command churn.
pub struct AppDataDir(pub PathBuf);

impl Global for AppDataDir {}

/// In-memory cache of the most recently closed window size so reopening from the tray
/// preserves user-resized dimensions within the same session.
#[derive(Default)]
pub(crate) struct LastWindowSize(pub(crate) Option<(u32, u32)>);

impl Global for LastWindowSize {}

/// Resolves persisted `(width, height)` from [`LocalMachineConfig`], clamping to safe desktop bounds.
pub fn resolve_saved_window_size(local: &LocalMachineConfig) -> Option<(u32, u32)> {
    match (local.window_width, local.window_height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((
            (w as f32).clamp(MIN_WINDOW_WIDTH_PX, MAX_WINDOW_WIDTH_PX) as u32,
            (h as f32).clamp(MIN_WINDOW_HEIGHT_PX, MAX_WINDOW_HEIGHT_PX) as u32,
        )),
        _ => None,
    }
}

/// Returns [`WindowOptions`] configured for Verve's 40px client-drawn [`TitleBar`], optionally
/// restoring persisted logical window dimensions.
pub fn default_main_window_options_with_size(
    cx: &App,
    saved_size: Option<(u32, u32)>,
) -> WindowOptions {
    let (width, height) = saved_size
        .map(|(w, h)| {
            (
                (w as f32).clamp(MIN_WINDOW_WIDTH_PX, MAX_WINDOW_WIDTH_PX),
                (h as f32).clamp(MIN_WINDOW_HEIGHT_PX, MAX_WINDOW_HEIGHT_PX),
            )
        })
        .unwrap_or((DEFAULT_WINDOW_WIDTH_PX, DEFAULT_WINDOW_HEIGHT_PX));

    let base = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH_PX), px(MIN_WINDOW_HEIGHT_PX))),
        app_id: Some("io.github.wangdiandao.verve".into()),
        ..Default::default()
    };

    let mut options = title_bar_window_options_with_height(base, px(TITLE_BAR_HEIGHT_PX));
    if let Some(ref mut titlebar) = options.titlebar {
        titlebar.title = Some("Verve".into());
    }
    options
}

/// Returns default [`WindowOptions`] configured for Verve's 40px client-drawn [`TitleBar`].
pub fn default_main_window_options(cx: &App) -> WindowOptions {
    let remembered = cx.try_global::<LastWindowSize>().and_then(|g| g.0);
    default_main_window_options_with_size(cx, remembered)
}

enum ActiveRouteView {
    Overview(Entity<OverviewView>),
    Proxies(Entity<ProxiesView>),
    Profiles(Entity<ProfilesView>),
    Activity(Entity<ActivityView>),
    Settings(Entity<SettingsView>),
}

impl ActiveRouteView {
    fn into_any_element(self_ref: &Self) -> AnyElement {
        match self_ref {
            Self::Overview(view) => view.clone().into_any_element(),
            Self::Proxies(view) => view.clone().into_any_element(),
            Self::Profiles(view) => view.clone().into_any_element(),
            Self::Activity(view) => view.clone().into_any_element(),
            Self::Settings(view) => view.clone().into_any_element(),
        }
    }

    fn notify(&self, cx: &mut App) {
        match self {
            Self::Overview(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Proxies(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Profiles(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Activity(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Settings(view) => view.update(cx, |_, cx| cx.notify()),
        }
    }
}

/// Crate-internal global weak reference to the most recently mounted [`AppShell`],
/// allowing [`crate::shell::TrayController`] to surface a quit confirmation dialog
/// via `AppShell`'s scoped [`ConfirmDialogHost`] without creating reference cycles.
pub(crate) struct ActiveAppShell(pub(crate) WeakEntity<AppShell>);

impl Global for ActiveAppShell {}

/// Root window view hosting the 40px TitleBar, animated expandable/collapsible [`NavigationRail`],
/// bottom telemetry pod, active feature outlet, scoped sheet/dialog hosts, and error Snackbar.
pub struct AppShell {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    active_route: RouteId,
    active_view: ActiveRouteView,
    sidebar_collapsed: bool,
    dismissed_alert_key: Option<String>,
    alert_action_busy: bool,
    rail_state: Entity<NavigationRailState>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
    snackbar_host: Entity<SnackbarHost>,
    shell_handle: ShellHandle,
    focus_handle: FocusHandle,
    _telemetry_lease: UiTelemetryLease,
    _store_sub: Subscription,
    _rail_obs: Subscription,
    _error_task: gpui::Task<()>,
}

impl AppShell {
    /// Mounts a fresh [`AppShell`] for a window, acquiring a scoped sidebar `Traffic` lease.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_shell_shortcuts(cx);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        window.on_window_should_close(cx, |window, cx| {
            // Persist the restore (windowed) size, not the maximized/fullscreen viewport, so the
            // next launch never opens as a giant "windowed" window.
            let restore = window.window_bounds().get_bounds().size;
            let width = f32::from(restore.width).round().max(MIN_WINDOW_WIDTH_PX) as u32;
            let height = f32::from(restore.height).round().max(MIN_WINDOW_HEIGHT_PX) as u32;
            if width >= MIN_WINDOW_WIDTH_PX as u32 && height >= MIN_WINDOW_HEIGHT_PX as u32 {
                cx.set_global(LastWindowSize(Some((width, height))));
                if let Some(dir) = cx.try_global::<AppDataDir>().map(|g| g.0.clone()) {
                    cx.background_executor()
                        .spawn(async move {
                            if let Ok(mgr) = ConfigManager::open(&dir)
                                && let Ok(mut local) = mgr.load_local()
                                && (local.window_width != Some(width)
                                    || local.window_height != Some(height))
                            {
                                local.window_width = Some(width);
                                local.window_height = Some(height);
                                if let Err(err) = mgr.save_local(&local) {
                                    tracing::warn!(
                                        error = %err,
                                        "failed to persist window geometry"
                                    );
                                }
                            }
                        })
                        .detach();
                }
            }
            true
        });

        let rail_state = cx.new(|_| NavigationRailState::new(RailMode::Expanded));
        let rail_obs = cx.observe(&rail_state, |_, _, cx| cx.notify());

        let sheet_host = cx.new(SideSheetHost::new);
        let confirm_host = cx.new(ConfirmDialogHost::new);
        let modal_host = cx.new(ModalDialogHost::new);
        let snackbar_host = cx.new(|_| SnackbarHost::default());

        let weak_shell = cx.weak_entity();
        let weak_shell_proxy = weak_shell.clone();
        cx.set_global(ActiveAppShell(weak_shell.clone()));
        let shell_handle = ShellHandle::new(
            sheet_host.downgrade(),
            confirm_host.downgrade(),
            modal_host.downgrade(),
            move |route, window, cx| {
                let _ = weak_shell.update(cx, |shell, cx| {
                    shell.navigate(route, window, cx);
                });
            },
            move |group_name, window, cx| {
                let _ = weak_shell_proxy.update(cx, |shell, cx| {
                    shell.navigate_to_proxy_group(group_name, window, cx);
                });
            },
        );

        let initial_route = RouteId::Overview;
        let active_view =
            Self::build_route_view(initial_route, &store, &commands, &shell_handle, cx);
        let telemetry_lease = store.read(cx).acquire_telemetry(TelemetryKind::Traffic);

        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, store, ev: &DomainChanged, window, cx| match ev.0 {
                DomainKind::Runtime => {
                    let current_key = runtime_alert_key(store.read(cx).runtime());
                    if this.dismissed_alert_key != current_key {
                        this.dismissed_alert_key = None;
                    }
                    this.maybe_auto_prompt_update(window, cx);
                    cx.notify();
                }
                DomainKind::Telemetry => {
                    cx.notify();
                }
                DomainKind::Settings => {
                    let syncable = store.read(cx).settings().syncable.clone();
                    if let Some(mode) = AppearanceMode::from_config_str(&syncable.theme_mode) {
                        let system_dark = matches!(
                            cx.window_appearance(),
                            WindowAppearance::Dark | WindowAppearance::VibrantDark
                        );
                        apply_theme(
                            build_material_theme(
                                mode,
                                syncable.theme_seed_color.or(Some(DEFAULT_SEED_ARGB)),
                                system_dark,
                            ),
                            cx,
                        );
                    }
                    crate::i18n::apply_locale(&syncable.locale);
                    crate::i18n::sync_editor_labels(cx);
                    this.active_view.notify(cx);
                    this.sheet_host.update(cx, |_, cx| cx.notify());
                    this.confirm_host.update(cx, |_, cx| cx.notify());
                    this.modal_host.update(cx, |_, cx| cx.notify());
                    cx.notify();
                }
                DomainKind::Activity | DomainKind::Proxies | DomainKind::Profiles => {}
            },
        );

        let toast_rx = commands.subscribe_toasts();
        let snackbar_weak = snackbar_host.downgrade();
        let error_task = window.spawn(cx, async move |cx| {
            // Replay the latest (coalesced) notifications raised while no window was open, e.g.
            // failures of tray actions while Verve lived only in the tray.
            let mut backlog = Vec::new();
            while let Ok(toast) = toast_rx.try_recv() {
                backlog.push(toast);
            }
            let mut pending: std::collections::VecDeque<ToastNotification> =
                coalesce_toast_backlog(backlog).into();
            loop {
                let toast = match pending.pop_front() {
                    Some(toast) => toast,
                    None => match toast_rx.recv().await {
                        Ok(toast) => toast,
                        Err(_) => break,
                    },
                };
                let tone = if toast.is_error {
                    SemanticTone::Danger
                } else {
                    SemanticTone::Default
                };
                let updated = cx.update(|window, cx| {
                    let _ = snackbar_weak.update(cx, |host, cx| {
                        host.push(Snackbar::new(toast.message).tone(tone), window, cx);
                    });
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        let shell = Self {
            store,
            commands,
            active_route: initial_route,
            active_view,
            sidebar_collapsed: false,
            dismissed_alert_key: None,
            alert_action_busy: false,
            rail_state,
            sheet_host,
            confirm_host,
            modal_host,
            snackbar_host,
            shell_handle,
            focus_handle,
            _telemetry_lease: telemetry_lease,
            _store_sub: store_sub,
            _rail_obs: rail_obs,
            _error_task: error_task,
        };
        shell.maybe_auto_prompt_update(window, cx);
        shell
    }

    fn maybe_auto_prompt_update(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_host.read(cx).is_open(cx) {
            return;
        }
        let (update, auto_check, skipped) = {
            let store = self.store.read(cx);
            (
                store.runtime().update.clone(),
                store.settings().local.auto_check_updates,
                store.settings().local.skipped_update_version.clone(),
            )
        };
        let already_prompted = cx
            .try_global::<AutoUpdatePromptedVersion>()
            .and_then(|g| g.0.clone());

        if !should_auto_prompt_update(
            update.latest.as_ref(),
            &update.stage,
            update.triggered_automatically,
            auto_check,
            skipped.as_deref(),
            already_prompted.as_deref(),
        ) {
            return;
        }
        if let Some(latest) = update.latest.as_ref() {
            cx.set_global(AutoUpdatePromptedVersion(Some(
                latest.latest_version.clone(),
            )));
            let _ = open_update_dialog(
                self.store.clone(),
                self.commands.clone(),
                self.shell_handle.clone(),
                window,
                cx,
            );
        }
    }

    /// Returns the currently active [`RouteId`].
    pub fn active_route(&self) -> RouteId {
        self.active_route
    }

    /// Returns `true` when the sidebar is collapsed into compact [`NavigationRail`] mode.
    pub fn is_sidebar_collapsed(&self) -> bool {
        self.sidebar_collapsed
    }

    /// Returns the retained [`NavigationRailState`] driving sidebar width transitions.
    pub fn rail_state(&self) -> &Entity<NavigationRailState> {
        &self.rail_state
    }

    /// Toggles [`NavigationRail`] between [`RailMode::Expanded`] and [`RailMode::Collapsed`]
    /// with a smooth Material 3 width transition.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        let target = if self.sidebar_collapsed {
            RailMode::Collapsed
        } else {
            RailMode::Expanded
        };
        self.rail_state.update(cx, |state, cx| {
            state.animate_to(target, cx);
        });
        cx.notify();
    }

    /// Switches the active route, closing any open side sheet and dropping the previous feature
    /// entity (and its telemetry leases).
    pub fn navigate(&mut self, route: RouteId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_route == route {
            return;
        }
        self.sheet_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
        self.active_route = route;
        self.active_view =
            Self::build_route_view(route, &self.store, &self.commands, &self.shell_handle, cx);
        cx.notify();
    }

    /// Navigates to [`RouteId::Proxies`] and expands, highlights, and scrolls to `group_name`.
    pub fn navigate_to_proxy_group(
        &mut self,
        group_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group_name = group_name.into();
        self.sheet_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
        if self.active_route != RouteId::Proxies {
            self.active_route = RouteId::Proxies;
            self.active_view = Self::build_route_view(
                RouteId::Proxies,
                &self.store,
                &self.commands,
                &self.shell_handle,
                cx,
            );
        }
        if let ActiveRouteView::Proxies(view) = &self.active_view {
            view.update(cx, |proxies, cx| {
                proxies.focus_group(&group_name, window, cx);
            });
        }
        cx.notify();
    }

    /// Returns the active [`ProxiesView`] entity when mounted on [`RouteId::Proxies`].
    pub fn active_proxies_view(&self) -> Option<Entity<ProxiesView>> {
        match &self.active_view {
            ActiveRouteView::Proxies(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Returns the active [`ActivityView`] entity when mounted on [`RouteId::Activity`].
    pub fn active_activity_view(&self) -> Option<Entity<ActivityView>> {
        match &self.active_view {
            ActiveRouteView::Activity(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Navigates to [`RouteId::Settings`] and selects `category`.
    pub fn navigate_to_settings_category(
        &mut self,
        category: SettingsCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sheet_host.update(cx, |host, cx| {
            host.close(window, cx);
        });
        if let ActiveRouteView::Settings(view) = &self.active_view {
            view.update(cx, |settings, cx| settings.select_category(category, cx));
            cx.notify();
            return;
        }
        self.active_route = RouteId::Settings;
        let store = self.store.clone();
        let commands = self.commands.clone();
        let shell = self.shell_handle.clone();
        self.active_view = ActiveRouteView::Settings(
            cx.new(|cx| SettingsView::with_category(store, commands, shell, category, cx)),
        );
        cx.notify();
    }

    /// Returns the currently visible runtime alert message (when `last_error` or
    /// `service_needs_repair` is active and has not been dismissed for this state).
    #[must_use]
    pub fn active_runtime_alert_message(&self, cx: &App) -> Option<String> {
        let runtime = self.store.read(cx).runtime();
        let key = runtime_alert_key(runtime)?;
        if self.dismissed_alert_key.as_deref() == Some(key.as_str()) {
            return None;
        }
        resolve_runtime_alert_message(runtime)
    }

    /// Dismisses the currently displayed runtime alert banner until a new error or repair state arrives.
    pub fn dismiss_runtime_alert(&mut self, cx: &mut Context<Self>) {
        self.dismissed_alert_key = runtime_alert_key(self.store.read(cx).runtime());
        cx.notify();
    }

    /// Triggers kernel restart from the runtime alert banner with an in-flight guard.
    pub fn trigger_alert_restart_kernel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.alert_action_busy {
            return false;
        }
        self.alert_action_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_restart_kernel().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.alert_action_busy = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("shell.runtime_alert.restarted_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Triggers privileged service repair/reinstall from the runtime alert banner with an in-flight guard.
    pub fn trigger_alert_repair_service(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.alert_action_busy {
            return false;
        }
        self.alert_action_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::Install)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.alert_action_busy = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("shell.runtime_alert.repaired_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Returns the root [`FocusHandle`] for this [`AppShell`] window.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Returns the shell capability handle passed to feature slices.
    pub fn shell_handle(&self) -> &ShellHandle {
        &self.shell_handle
    }

    /// Returns the scoped [`SideSheetHost`] entity.
    pub fn sheet_host(&self) -> &Entity<SideSheetHost> {
        &self.sheet_host
    }

    /// Returns the scoped [`ConfirmDialogHost`] entity.
    pub fn confirm_host(&self) -> &Entity<ConfirmDialogHost> {
        &self.confirm_host
    }

    /// Returns the scoped [`ModalDialogHost`] entity.
    pub fn modal_host(&self) -> &Entity<ModalDialogHost> {
        &self.modal_host
    }

    /// Returns the underlying [`UiStore`] entity.
    pub fn store(&self) -> &Entity<UiStore> {
        &self.store
    }

    fn build_route_view(
        route: RouteId,
        store: &Entity<UiStore>,
        commands: &CommandDispatcher,
        shell: &ShellHandle,
        cx: &mut Context<Self>,
    ) -> ActiveRouteView {
        let store = store.clone();
        let commands = commands.clone();
        let shell = shell.clone();

        match route {
            RouteId::Overview => ActiveRouteView::Overview(
                cx.new(|cx| OverviewView::new(store, commands, shell, cx)),
            ),
            RouteId::Proxies => {
                ActiveRouteView::Proxies(cx.new(|cx| ProxiesView::new(store, commands, shell, cx)))
            }
            RouteId::Profiles => ActiveRouteView::Profiles(
                cx.new(|cx| ProfilesView::new(store, commands, shell, cx)),
            ),
            RouteId::Activity => ActiveRouteView::Activity(
                cx.new(|cx| ActivityView::new(store, commands, shell, cx)),
            ),
            RouteId::Settings => ActiveRouteView::Settings(
                cx.new(|cx| SettingsView::new(store, commands, shell, cx)),
            ),
        }
    }

    fn render_telemetry_pod(&self, collapsed: bool, cx: &mut Context<Self>) -> AnyElement {
        let tokens = theme_tokens(cx);
        let telemetry = self.store.read(cx).telemetry();
        let down_text = format_throughput_bps(telemetry.download_bps);
        let up_text = format_throughput_bps(telemetry.upload_bps);

        if collapsed {
            return div()
                .w_full()
                .px(px(4.0))
                .py(px(6.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(tokens.surface_container_high)
                        .border_1()
                        .border_color(tokens.outline_variant)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.primary)
                        .truncate()
                        .child(format!("↓{down_text}")),
                )
                .into_any_element();
        }

        div()
            .w_full()
            .p(px(10.0))
            .rounded(px(12.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.primary)
                            .child(format!("↓ {down_text}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.tertiary)
                            .child(format!("↑ {up_text}")),
                    ),
            )
            .child(
                MiniSparkline::from_iter_window(
                    telemetry.traffic_history.iter().map(|s| TrafficDataPoint {
                        up_bps: s.up_bps,
                        down_bps: s.down_bps,
                    }),
                    ChartWindow::OneMinute,
                )
                .height(px(36.0)),
            )
            .child(
                div().text_xs().text_color(tokens.on_surface_variant).child(
                    rust_i18n::t!(
                        "shell.telemetry.ram",
                        value = format_bytes(telemetry.memory_bytes)
                    )
                    .into_owned(),
                ),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = theme_tokens(cx);
        let collapsed = self.sidebar_collapsed;

        let nav_items_vec: Vec<NavigationItem> = route_registry()
            .iter()
            .map(|desc| {
                let icon = if collapsed {
                    desc.route.icon().size(px(24.0))
                } else {
                    desc.route.icon()
                };
                let mut item =
                    NavigationItem::new(desc.id, desc.route.localized_label()).icon(icon);
                if collapsed {
                    item = item.label_content(div()).indicator_padding(
                        LogicalEdges::symmetric(16.0, 8.0),
                        LogicalEdges::symmetric(16.0, 0.0),
                    );
                }
                item
            })
            .collect();

        let nav_entity = cx.weak_entity();
        let nav_items = NavigationItems::new(
            "verve-primary-nav",
            rust_i18n::t!("shell.primary_nav").into_owned(),
            nav_items_vec,
        )
        .selected(self.active_route.id_str())
        .on_select(move |id, window, cx| {
            if let Some(route) = RouteId::from_id_str(id.as_ref()) {
                let _ = nav_entity.update(cx, |shell, cx| {
                    shell.navigate(route, window, cx);
                });
            }
        });

        let footer = div()
            .w_full()
            .px(if collapsed { px(0.0) } else { px(8.0) })
            .pb(if collapsed { px(0.0) } else { px(4.0) })
            .child(self.render_telemetry_pod(collapsed, cx));

        let mut rail_slot = div().flex_1().min_h_0();
        if !collapsed {
            rail_slot = rail_slot.mt(px(RAIL_EMPTY_TITLE_OFFSET_PX));
        }

        div()
            .h_full()
            .flex()
            .flex_col()
            .flex_none()
            .overflow_hidden()
            .border_r_1()
            .border_color(tokens.outline_variant)
            .child(
                rail_slot.child(
                    NavigationRail::new("verve-nav-rail", nav_items)
                        .state(&self.rail_state)
                        .expanded_width(px(SIDEBAR_EXPANDED_WIDTH_PX))
                        .content_padding(LogicalEdges::new(8.0, 4.0, 8.0, 4.0))
                        .header_spacing(px(0.0))
                        .title("")
                        .colors(NavigationRailColors {
                            container: Some(tokens.surface_container_low),
                            ..Default::default()
                        })
                        .footer(footer),
                ),
            )
            .into_any_element()
    }
    fn render_runtime_alert_banner(
        &self,
        runtime: &RuntimeSlice,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = runtime_alert_key(runtime)?;
        if self.dismissed_alert_key.as_deref() == Some(key.as_str()) {
            return None;
        }
        let message = resolve_runtime_alert_message(runtime)?;

        let needs_repair = runtime.service_needs_repair;
        let title = if needs_repair {
            rust_i18n::t!("shell.runtime_alert.service_repair_title").into_owned()
        } else if matches!(
            runtime.kernel_recovery,
            KernelRecoveryState::Restarting { .. }
        ) {
            rust_i18n::t!("shell.runtime_alert.kernel_restarting_title").into_owned()
        } else {
            rust_i18n::t!("shell.runtime_alert.kernel_error_title").into_owned()
        };
        let icon = if needs_repair {
            symbol_icon(Symbol::BUILD)
        } else {
            symbol_icon(Symbol::ERROR)
        };

        let primary_weak = cx.weak_entity();
        let primary_btn = if needs_repair {
            Button::filled(
                "shell-alert-repair-service",
                rust_i18n::t!("shell.runtime_alert.repair_service").into_owned(),
            )
            .size(ControlSize::Small)
            .tone(SemanticTone::Danger)
            .leading_icon(symbol_icon(Symbol::BUILD))
            .loading(self.alert_action_busy)
            .on_activate(move |window, cx| {
                let _ = primary_weak.update(cx, |shell, cx| {
                    shell.trigger_alert_repair_service(window, cx);
                });
            })
        } else {
            Button::filled(
                "shell-alert-restart-kernel",
                rust_i18n::t!("shell.runtime_alert.restart_kernel").into_owned(),
            )
            .size(ControlSize::Small)
            .tone(SemanticTone::Danger)
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .loading(self.alert_action_busy)
            .on_activate(move |window, cx| {
                let _ = primary_weak.update(cx, |shell, cx| {
                    shell.trigger_alert_restart_kernel(window, cx);
                });
            })
        };

        let settings_weak = cx.weak_entity();
        let target_category = if needs_repair {
            SettingsCategory::Network
        } else {
            SettingsCategory::Kernel
        };
        let settings_btn = Button::outlined(
            "shell-alert-open-settings",
            if needs_repair {
                rust_i18n::t!("shell.runtime_alert.open_service_settings").into_owned()
            } else {
                rust_i18n::t!("shell.runtime_alert.open_kernel_settings").into_owned()
            },
        )
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger)
        .disabled(self.alert_action_busy)
        .on_activate(move |window, cx| {
            let _ = settings_weak.update(cx, |shell, cx| {
                shell.navigate_to_settings_category(target_category, window, cx);
            });
        });

        let dismiss_weak = cx.weak_entity();
        let banner = Banner::new("shell-runtime-alert-banner", message)
            .title(title)
            .tone(SemanticTone::Danger)
            .icon(icon)
            .actions_content(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(primary_btn)
                    .child(settings_btn),
            )
            .dismiss_label(rust_i18n::t!("shell.runtime_alert.dismiss").into_owned())
            .on_dismiss(move |_, cx| {
                let _ = dismiss_weak.update(cx, |shell, cx| {
                    shell.dismiss_runtime_alert(cx);
                });
            });

        Some(
            div()
                .flex_none()
                .w_full()
                .px(px(14.0))
                .pt(px(10.0))
                .child(banner)
                .into_any_element(),
        )
    }
}

fn runtime_alert_key(runtime: &RuntimeSlice) -> Option<String> {
    let err = runtime
        .last_error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if err.is_none() && !runtime.service_needs_repair {
        return None;
    }
    Some(format!(
        "{}|{}",
        runtime.service_needs_repair,
        err.unwrap_or("")
    ))
}

/// Resolves the title-bar health indicator state and label, including automatic crash
/// recovery and the first-start geo database download.
#[must_use]
pub fn resolve_health_indicator(runtime: &RuntimeSlice) -> (KernelHealthState, String) {
    if runtime.kernel_running {
        return (
            KernelHealthState::Running,
            rust_i18n::t!("shell.health.running", port = runtime.mixed_port).into_owned(),
        );
    }
    if let KernelRecoveryState::Restarting {
        attempt,
        max_attempts,
        ..
    } = runtime.kernel_recovery
    {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!(
                "shell.health.restarting",
                attempt = attempt,
                max = max_attempts
            )
            .into_owned(),
        );
    }
    if let Some(percent) = runtime.geo_data.progress_percent() {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!("shell.health.geo_downloading", percent = percent).into_owned(),
        );
    }
    if runtime.service_needs_repair {
        return (
            KernelHealthState::Fault,
            rust_i18n::t!("shell.health.repair_needed").into_owned(),
        );
    }
    if runtime.last_error.is_some() {
        return (
            KernelHealthState::Fault,
            rust_i18n::t!("shell.health.fault").into_owned(),
        );
    }
    if matches!(runtime.geo_data, GeoDataState::Failed { .. }) {
        return (
            KernelHealthState::Fault,
            rust_i18n::t!("shell.health.geo_failed").into_owned(),
        );
    }
    (
        KernelHealthState::Stopped,
        rust_i18n::t!("shell.health.stopped").into_owned(),
    )
}

/// Resolves the human-readable alert message for [`RuntimeSlice::last_error`] or
/// [`RuntimeSlice::service_needs_repair`].
#[must_use]
pub fn resolve_runtime_alert_message(runtime: &RuntimeSlice) -> Option<String> {
    let err = runtime
        .last_error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if runtime.service_needs_repair {
        if let Some(err) = err {
            return Some(err.to_owned());
        }
        if let ServiceStatus::Unavailable { reason: Some(msg) } = &runtime.service_status {
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        return Some(rust_i18n::t!("shell.runtime_alert.service_repair_fallback").into_owned());
    }
    err.map(str::to_owned)
}

/// Resolves the tooltip text attached to the `TitleBar` kernel health pill, including any
/// active runtime error, geo-data failure, previous-revision fallback notice, or kernel version.
#[must_use]
pub fn resolve_health_tooltip(runtime: &RuntimeSlice) -> Option<String> {
    let geo_failure = match &runtime.geo_data {
        GeoDataState::Failed { message } if !runtime.kernel_running => Some(message.clone()),
        _ => None,
    };
    let previous_revision = runtime
        .running_previous_revision
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(|reason| {
            rust_i18n::t!("shell.health.previous_revision_tooltip", reason = reason).into_owned()
        });
    let primary = resolve_runtime_alert_message(runtime).or(geo_failure);
    match (primary, previous_revision) {
        (Some(msg), Some(prev)) => Some(format!("{msg}\n{prev}")),
        (Some(msg), None) => Some(msg),
        (None, Some(prev)) => Some(prev),
        (None, None) => runtime
            .kernel_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
    }
}

impl Render for AppShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let runtime = self.store.read(cx).runtime().clone();

        let shell_entity = cx.weak_entity();
        let collapse_btn = IconButton::new(
            "verve-sidebar-toggle",
            if self.sidebar_collapsed {
                rust_i18n::t!("shell.expand_nav").into_owned()
            } else {
                rust_i18n::t!("shell.collapse_nav").into_owned()
            },
            Icon::new(if self.sidebar_collapsed {
                IconName::LeftPanelOpen
            } else {
                IconName::LeftPanelClose
            }),
        )
        .size(ControlSize::Small)
        .on_activate(move |_, cx| {
            let _ = shell_entity.update(cx, |shell, cx| shell.toggle_sidebar(cx));
        });

        let (health_state, health_label) = resolve_health_indicator(&runtime);

        let health_pill = HealthIndicator::new(health_state).label(health_label);
        let health_tooltip = resolve_health_tooltip(&runtime);
        let health_widget = match health_tooltip {
            Some(tip) => {
                Tooltip::plain("verve-health-tooltip", health_pill, tip).into_any_element()
            }
            None => health_pill.into_any_element(),
        };

        let title_bar = TitleBar::new("verve-title-bar")
            .height(px(TITLE_BAR_HEIGHT_PX))
            .title("Verve")
            .caption_labels(CaptionButtonLabels {
                minimize: rust_i18n::t!("shell.window.minimize").into_owned().into(),
                maximize: rust_i18n::t!("shell.window.maximize").into_owned().into(),
                restore: rust_i18n::t!("shell.window.restore").into_owned().into(),
                close: rust_i18n::t!("shell.window.close").into_owned().into(),
            })
            .leading(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(collapse_btn)
                    .child(img(verve_brand_icon()).size(px(20.0)).rounded(px(5.0))),
            )
            .trailing(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pr(px(8.0))
                    .child(health_widget),
            );

        let sidebar = self.render_sidebar(cx);

        let mut content_outlet = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(tokens.surface)
            .flex()
            .flex_col();
        if let Some(crash_banner) =
            crate::shell::crash_notice::render_crash_notice_banner(&self.commands, cx)
        {
            content_outlet = content_outlet.child(crash_banner);
        }
        if let Some(alert_banner) = self.render_runtime_alert_banner(&runtime, cx) {
            content_outlet = content_outlet.child(alert_banner);
        }
        content_outlet = content_outlet.child(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(ActiveRouteView::into_any_element(&self.active_view)),
        );

        let main_scaffold = Scaffold::new("verve-shell-scaffold", content_outlet)
            .rail(sidebar)
            .snackbar(self.snackbar_host.clone());

        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .key_context(SHELL_KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &NavigateOverview, window, cx| {
                this.navigate(RouteId::Overview, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateProxies, window, cx| {
                this.navigate(RouteId::Proxies, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateProfiles, window, cx| {
                this.navigate(RouteId::Profiles, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateActivity, window, cx| {
                this.navigate(RouteId::Activity, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateSettings, window, cx| {
                this.navigate(RouteId::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.toggle_sidebar(cx);
            }))
            .flex()
            .flex_col()
            .bg(tokens.surface)
            .text_color(tokens.on_surface)
            .child(title_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(main_scaffold)
                    .child(self.sheet_host.clone()),
            )
            .child(self.confirm_host.clone())
            .child(self.modal_host.clone())
    }
}
