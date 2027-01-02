//! Application-level system tray controller living independently of GPUI windows.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AsyncApp, ClipboardItem, Context, Entity, Subscription, WeakEntity,
};
use tokio::sync::mpsc;
use verve_core::config::ProfileSource;
use verve_core::kernel::{ProxyMode, TelemetryKind};
use verve_core::sys::{
    MAX_TRAY_GROUPS, MAX_TRAY_NODES_SINGLE_GROUP, MAX_TRAY_PROFILES, TrayAction, TrayBackend,
    TrayDynamicMenu, TrayMenuLabels, TrayMenuState, TrayMoreItem, TrayOutboundGroup,
    TrayOutboundNodeItem, TrayProfileItem, TrayRichAction, adaptive_tray_nodes_per_group,
    bounded_tray_indices,
};
use verve_core::{DomainKind, ProfilesSlice, ProxiesSlice, RuntimeSlice, TelemetrySlice};
use verve_ui_kit::format_throughput_bps;

use crate::bridge::{
    CommandDispatcher, DomainChanged, LOOPBACK_PROXY_HOST, TerminalShell, UiStore,
    UiTelemetryLease, format_terminal_proxy_command,
};
use crate::shell::nav::{RouteId, route_registry};
use crate::shell::os_open::open_path;
use crate::shell::sheet_host::ConfirmDialogSpec;
use crate::shell::window::{ActiveAppShell, AppShell, persist_window_geometry};

const IDLE_MEMORY_TRIM_DELAY: Duration = Duration::from_millis(300);
/// Minimum interval between two tray tooltip speed updates.
pub const TRAY_SPEED_TOOLTIP_INTERVAL: Duration = Duration::from_secs(2);
/// Trailing-edge throttle interval for consecutive delay-only tray menu updates outside batch
/// delay testing.
pub const TRAY_DELAY_FLUSH_INTERVAL: Duration = Duration::from_millis(1500);

/// Factory opening a fresh main [`crate::shell::AppShell`] window asynchronously.
pub type WindowOpener = Rc<dyn Fn(&mut App) -> gpui::Task<gpui::Result<AnyWindowHandle>>>;

/// Callback invoked when the user triggers Quit from the system tray.
pub type QuitCallback = Rc<dyn Fn(&mut App)>;

/// Only these inputs affect dynamic items. Never retain a previous topology.
struct MenuInputs {
    profiles: verve_core::Revision,
    proxies: verve_core::Revision,
    active: Option<String>,
    mode: ProxyMode,
    running: bool,
    locale: crate::i18n::AppLocale,
}

impl MenuInputs {
    fn new(
        runtime: &RuntimeSlice,
        profiles: &ProfilesSlice,
        proxies: &ProxiesSlice,
        locale: crate::i18n::AppLocale,
    ) -> Self {
        Self {
            profiles: profiles.revision,
            proxies: proxies.revision,
            active: runtime.active_profile_id.clone(),
            mode: runtime.proxy_mode,
            running: runtime.kernel_running,
            locale,
        }
    }

    fn matches(
        &self,
        runtime: &RuntimeSlice,
        profiles: &ProfilesSlice,
        proxies: &ProxiesSlice,
        locale: crate::i18n::AppLocale,
    ) -> bool {
        self.profiles == profiles.revision
            && self.proxies == proxies.revision
            && self.active == runtime.active_profile_id
            && self.mode == runtime.proxy_mode
            && self.running == runtime.kernel_running
            && self.locale == locale
    }
}

/// Application-level tray controller managing menu state, dynamic submenus, window visibility,
/// and tray actions.
///
/// Survives closing the main GPUI window so Verve stays resident in the system tray and can
/// recreate the window on demand from the latest [`UiStore`] state.
pub struct TrayController {
    backend: Box<dyn TrayBackend>,
    state: TrayMenuState,
    menu_inputs: MenuInputs,
    dynamic_menu: TrayDynamicMenu,
    pending_dynamic_menu: Option<TrayDynamicMenu>,
    last_dynamic_push: Instant,
    pending_dynamic_flush_task: Option<gpui::Task<()>>,
    was_delay_testing: bool,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    main_window: Option<AnyWindowHandle>,
    route_watch: Option<(WeakEntity<AppShell>, Subscription)>,
    pending_route: Option<RouteId>,
    open_window: WindowOpener,
    on_quit: QuitCallback,
    quitting: bool,
    pending_trim_task: Option<gpui::Task<()>>,
    tooltip_detail: String,
    last_tooltip_update: Option<Instant>,
    traffic_lease: Option<UiTelemetryLease>,
    _store_sub: Subscription,
    _action_task: gpui::Task<()>,
    _rich_action_task: Option<gpui::Task<()>>,
}

impl TrayController {
    /// Creates a new [`TrayController`], binds it to `store` and `action_rx`, and syncs initial state.
    pub fn new(
        backend: Box<dyn TrayBackend>,
        action_rx: mpsc::UnboundedReceiver<TrayAction>,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        open_window: WindowOpener,
        on_quit: Option<QuitCallback>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_rich_actions(
            backend,
            action_rx,
            None,
            store,
            commands,
            open_window,
            on_quit,
            cx,
        )
    }

    /// Creates a new [`TrayController`] listening to both core [`TrayAction`] events and optional
    /// dynamic [`TrayRichAction`] events (Profiles submenu, primary outbound submenu, Restart Kernel).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_rich_actions(
        backend: Box<dyn TrayBackend>,
        mut action_rx: mpsc::UnboundedReceiver<TrayAction>,
        rich_action_rx: Option<mpsc::UnboundedReceiver<TrayRichAction>>,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        open_window: WindowOpener,
        on_quit: Option<QuitCallback>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (initial_state, initial_dynamic, menu_inputs, initial_delay_testing) = {
            let store_ref = store.read(cx);
            let runtime = store_ref.runtime();
            let settings = store_ref.settings();
            let proxies = store_ref.proxies();
            let locale = settings.syncable.locale.as_str();
            let language = crate::i18n::apply_locale(locale);
            let state = TrayMenuState {
                window_visible: false,
                active_page: None,
                proxy_mode: proxy_mode_str(runtime.proxy_mode).to_owned(),
                system_proxy_enabled: runtime.system_proxy_enabled,
                tun_enabled: runtime.tun_enabled,
                kernel_error: kernel_error(runtime, settings.local.service_mode_enabled),
                labels: tray_labels_for_locale(locale),
            };
            let dynamic = build_dynamic_menu(runtime, store_ref.profiles(), proxies, locale);
            (
                state,
                dynamic,
                MenuInputs::new(runtime, store_ref.profiles(), proxies, language),
                !proxies.delay_testing.is_empty(),
            )
        };

        let store_sub = cx.subscribe(&store, |this, _store, ev: &DomainChanged, cx| {
            if ev.0 == DomainKind::Telemetry {
                this.sync_speed_tooltip(cx);
                return;
            }
            if matches!(
                ev.0,
                DomainKind::Runtime
                    | DomainKind::Settings
                    | DomainKind::Profiles
                    | DomainKind::Proxies
            ) {
                this.sync_from_store(cx);
            }
        });

        let weak = cx.weak_entity();
        cx.on_window_closed(move |cx, closed_id| {
            let weak = weak.clone();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |ctrl, cx| {
                    ctrl.handle_window_closed(closed_id, cx);
                });
            });
        })
        .detach();

        let action_task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Some(action) = action_rx.recv().await {
                if this
                    .update(cx, |ctrl, cx| ctrl.handle_action(action, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        // Platform and headless rich tray backends forward legacy `TrayAction` values on both
        // `action_rx` and `rich_action_rx` (`TrayRichAction::Basic`), so we ignore `Basic` here
        // to avoid double execution while handling all rich-only submenu actions.
        let rich_action_task = rich_action_rx.map(|mut rx| {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                while let Some(action) = rx.recv().await {
                    if matches!(action, TrayRichAction::Basic(_)) {
                        continue;
                    }
                    if this
                        .update(cx, |ctrl, cx| ctrl.handle_rich_action(action, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });

        let mut controller = Self {
            backend,
            state: initial_state,
            menu_inputs,
            dynamic_menu: initial_dynamic,
            pending_dynamic_menu: None,
            last_dynamic_push: Instant::now(),
            pending_dynamic_flush_task: None,
            was_delay_testing: initial_delay_testing,
            store,
            commands,
            main_window: None,
            route_watch: None,
            pending_route: None,
            open_window,
            on_quit: on_quit.unwrap_or_else(|| Rc::new(|cx| cx.quit())),
            quitting: false,
            pending_trim_task: None,
            tooltip_detail: String::new(),
            last_tooltip_update: None,
            traffic_lease: None,
            _store_sub: store_sub,
            _action_task: action_task,
            _rich_action_task: rich_action_task,
        };
        controller.push_tray_state();
        controller.push_dynamic_menu();
        controller.sync_traffic_lease(controller.menu_inputs.running, cx);
        controller
    }

    /// Returns the speed line currently shown under the tray tooltip (empty when stopped).
    pub fn tooltip_detail(&self) -> &str {
        &self.tooltip_detail
    }

    /// Returns `true` when backed by a real OS tray icon rather than a headless fallback.
    pub fn is_native_tray(&self) -> bool {
        self.backend.is_native()
    }

    /// Whether the tray holds its own traffic telemetry lease (only while the kernel runs).
    pub fn holds_traffic_lease(&self) -> bool {
        self.traffic_lease.is_some()
    }

    /// Keeps a traffic stream open while the kernel runs so the tooltip speed stays live even
    /// when no window is open; released as soon as the kernel stops.
    fn sync_traffic_lease(&mut self, kernel_running: bool, cx: &mut Context<Self>) {
        if kernel_running {
            if self.traffic_lease.is_none() {
                self.traffic_lease = Some(
                    self.store
                        .read(cx)
                        .acquire_telemetry(TelemetryKind::Traffic),
                );
            }
        } else {
            self.traffic_lease = None;
            self.set_tooltip_detail(String::new());
        }
    }

    /// Updates the tooltip speed line at most every [`TRAY_SPEED_TOOLTIP_INTERVAL`].
    fn sync_speed_tooltip(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        if !store.runtime().kernel_running {
            return;
        }
        if self
            .last_tooltip_update
            .is_some_and(|at| at.elapsed() < TRAY_SPEED_TOOLTIP_INTERVAL)
        {
            return;
        }
        let detail = speed_tooltip_line(store.telemetry(), &store.settings().syncable.locale);
        self.last_tooltip_update = Some(Instant::now());
        self.set_tooltip_detail(detail);
    }

    fn set_tooltip_detail(&mut self, detail: String) {
        if detail == self.tooltip_detail {
            return;
        }
        if let Err(err) = self.backend.update_tooltip_detail(&detail) {
            tracing::warn!(error = %err, "failed to update tray tooltip");
        }
        self.tooltip_detail = detail;
    }

    /// Returns the most recently synced [`TrayMenuState`].
    pub fn menu_state(&self) -> &TrayMenuState {
        &self.state
    }

    /// Returns the most recently synced [`TrayDynamicMenu`].
    pub fn dynamic_menu(&self) -> &TrayDynamicMenu {
        &self.dynamic_menu
    }

    /// Returns the currently open main window handle, if any.
    pub fn active_window(&self) -> Option<AnyWindowHandle> {
        self.main_window
    }

    /// Attaches an externally opened main window and updates `window_visible = true`.
    pub fn attach_window(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        self.pending_trim_task = None;
        self.main_window = Some(handle);
        self.state.active_page = None;
        self.route_watch = cx
            .try_global::<ActiveAppShell>()
            .and_then(|active| active.0.upgrade())
            .map(|shell| {
                self.state.active_page = Some(shell.read(cx).active_route().id_str().to_owned());
                let watch = cx.observe(&shell, |this, shell, cx| {
                    let page = shell.read(cx).active_route().id_str();
                    if this.state.active_page.as_deref() != Some(page) {
                        this.state.active_page = Some(page.to_owned());
                        this.push_tray_state();
                    }
                });
                (shell.downgrade(), watch)
            });
        self.state.window_visible = true;
        self.push_tray_state();
        cx.notify();
    }

    /// Opens a new main window if none is open, or activates the existing one.
    ///
    /// Dropping the returned task before it completes cancels an in-flight window open;
    /// callers that do not need the handle should detach it (or await it).
    pub fn show_or_focus_window(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui::Task<gpui::Result<AnyWindowHandle>> {
        if let Some(handle) = self.main_window
            && cx
                .windows()
                .iter()
                .any(|w| w.window_id() == handle.window_id())
        {
            let _ = handle.update(cx, |_, window, _| {
                window.activate_window();
            });
            if !self.state.window_visible {
                self.state.window_visible = true;
                self.push_tray_state();
            }
            return gpui::Task::ready(Ok(handle));
        }

        let open_task = (self.open_window)(cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let handle = open_task.await?;
            let resolved = this.update(cx, |ctrl, cx| {
                if ctrl.quitting {
                    let _ = handle.update(cx, |_, window, _| {
                        window.remove_window();
                    });
                    return handle;
                }
                if let Some(existing) = ctrl.main_window
                    && existing.window_id() != handle.window_id()
                    && cx
                        .windows()
                        .iter()
                        .any(|w| w.window_id() == existing.window_id())
                {
                    let _ = handle.update(cx, |_, window, _| {
                        window.remove_window();
                    });
                    let _ = existing.update(cx, |_, window, _| {
                        window.activate_window();
                    });
                    return existing;
                }
                ctrl.attach_window(handle, cx);
                handle
            });
            Ok(resolved.unwrap_or(handle))
        })
    }

    fn open_quit_confirm_or_quit(
        &mut self,
        window_handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let active_shell = cx
            .try_global::<ActiveAppShell>()
            .and_then(|global| global.0.upgrade());
        if let Some(shell) = active_shell {
            let weak_tray = cx.weak_entity();
            let shell_handle = shell.read(cx).shell_handle().clone();
            let spec = ConfirmDialogSpec::new(
                rust_i18n::t!("tray.quit_confirm_title").into_owned(),
                rust_i18n::t!("tray.quit_confirm_desc").into_owned(),
                rust_i18n::t!("tray.quit_confirm_btn").into_owned(),
                move |_, cx| {
                    let _ = weak_tray.update(cx, |ctrl, cx| {
                        ctrl.perform_quit(cx);
                    });
                },
            )
            .destructive(true);
            let _ = window_handle.update(cx, |_, window, cx| {
                shell_handle.open_confirm(spec, window, cx);
            });
        } else {
            self.perform_quit(cx);
        }
    }

    /// Closes the main window if currently open, persisting its geometry first and leaving the
    /// app resident in the tray.
    pub fn hide_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.main_window.take() {
            let commands = self.commands.clone();
            let _ = handle.update(cx, |_, window, cx| {
                persist_window_geometry(window, &commands, cx);
                window.remove_window();
            });
        }
        self.route_watch = None;
        self.state.active_page = None;
        self.state.window_visible = false;
        self.push_tray_state();
        cx.notify();
    }

    /// Processes a [`TrayAction`] originating from the platform tray or test harness.
    pub fn handle_action(&mut self, action: TrayAction, cx: &mut Context<Self>) {
        match action {
            TrayAction::ShowWindow => {
                let task = self.show_or_focus_window(cx);
                cx.spawn(async move |_, _| {
                    if let Err(err) = task.await {
                        tracing::warn!(error = %err, "failed to show main window from tray");
                    }
                })
                .detach();
            }
            TrayAction::HideWindow => {
                self.hide_window(cx);
            }
            TrayAction::ToggleWindow => {
                if let Some(handle) = self
                    .main_window
                    .filter(|h| cx.windows().iter().any(|w| w.window_id() == h.window_id()))
                {
                    let is_visible_and_active = handle
                        .update(cx, |_, window, _| {
                            window.is_visible() && window.is_window_active()
                        })
                        .unwrap_or(false);
                    if is_visible_and_active {
                        self.hide_window(cx);
                    } else {
                        let _ = handle.update(cx, |_, window, _| {
                            window.activate_window();
                        });
                        if !self.state.window_visible {
                            self.state.window_visible = true;
                            self.push_tray_state();
                        }
                    }
                } else {
                    let task = self.show_or_focus_window(cx);
                    cx.spawn(async move |_, _| {
                        if let Err(err) = task.await {
                            tracing::warn!(error = %err, "failed to toggle main window from tray");
                        }
                    })
                    .detach();
                }
            }
            TrayAction::SetProxyMode(mode_str) => {
                let mode = match mode_str.trim().to_ascii_lowercase().as_str() {
                    "global" => ProxyMode::Global,
                    "direct" => ProxyMode::Direct,
                    _ => ProxyMode::Rule,
                };
                self.commands.set_proxy_mode(mode);
            }
            TrayAction::ToggleSystemProxy => {
                let next = !self.store.read(cx).runtime().system_proxy_enabled;
                self.commands.set_system_proxy(next);
            }
            TrayAction::ToggleTun => {
                let next = !self.store.read(cx).runtime().tun_enabled;
                self.commands.set_tun_enabled(next);
            }
            TrayAction::Quit => {
                let confirm_on_exit = self.store.read(cx).settings().syncable.confirm_on_exit;
                if !confirm_on_exit {
                    self.perform_quit(cx);
                    return;
                }

                let task = self.show_or_focus_window(cx);
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    match task.await {
                        Ok(window_handle) => {
                            let _ = this.update(cx, |ctrl, cx| {
                                ctrl.open_quit_confirm_or_quit(window_handle, cx);
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to open window for quit confirmation; quitting immediately");
                            let _ = this.update(cx, |ctrl, cx| {
                                ctrl.perform_quit(cx);
                            });
                        }
                    }
                })
                .detach();
            }
        }
    }

    fn open_page(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(page) = RouteId::from_id_str(id) else {
            return;
        };
        if self.quitting || self.pending_route.replace(page).is_some() {
            return;
        }
        let task = self.show_or_focus_window(cx);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |tray, cx| {
                let route = tray.pending_route.take();
                let handle = match result {
                    Ok(handle) => handle,
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to open page from tray");
                        return;
                    }
                };
                if !tray.quitting
                    && tray
                        .main_window
                        .is_some_and(|current| current.window_id() == handle.window_id())
                    && let Some(route) = route
                    && let Some(shell) = tray
                        .route_watch
                        .as_ref()
                        .and_then(|(shell, _)| shell.upgrade())
                {
                    let _ = handle.update(cx, |_, window, cx| {
                        shell.update(cx, |shell, cx| shell.navigate(route, window, cx));
                    });
                }
            });
        })
        .detach();
    }

    /// Processes a rich dynamic [`TrayRichAction`] (profile switch, outbound switch, kernel restart).
    pub fn handle_rich_action(&mut self, action: TrayRichAction, cx: &mut Context<Self>) {
        match action {
            TrayRichAction::OpenPage(id) => self.open_page(&id, cx),
            TrayRichAction::Basic(basic) => self.handle_action(basic, cx),
            TrayRichAction::SelectProfile(profile_id) => {
                self.commands.activate_profile(profile_id);
            }
            TrayRichAction::SelectOutboundNode { group, node } => {
                self.commands.select_proxy(group, node);
            }
            TrayRichAction::RestartKernel => {
                self.commands.restart_kernel();
            }
            TrayRichAction::CloseAllConnections => {
                self.commands.close_connection(None);
            }
            TrayRichAction::CopyTerminalProxyCommand => {
                let (port, shell) = {
                    let store = self.store.read(cx);
                    (
                        store.runtime().mixed_port,
                        TerminalShell::resolve_preferred(
                            store.settings().local.terminal_shell.as_deref(),
                        ),
                    )
                };
                let command = format_terminal_proxy_command(shell, LOOPBACK_PROXY_HOST, port);
                cx.write_to_clipboard(ClipboardItem::new_string(command));
                self.commands.notify_info(
                    rust_i18n::t!("overview.terminal_proxy.copied", shell = shell.label())
                        .into_owned(),
                );
            }
            TrayRichAction::OpenDataDir | TrayRichAction::OpenLogsDir => {
                let logs = action == TrayRichAction::OpenLogsDir;
                let commands = self.commands.clone();
                cx.spawn(
                    async move |_, _| match commands.request_get_app_directories().await {
                        Ok(dirs) => {
                            let target = if logs { dirs.logs_dir } else { dirs.data_dir };
                            if let Err(err) = open_path(&target) {
                                commands.notify_error(err);
                            }
                        }
                        Err(err) => commands.notify_core_error(&err),
                    },
                )
                .detach();
            }
            TrayRichAction::UpdateActiveProfile => {
                if let Some(id) = active_remote_profile_id(
                    self.store.read(cx).runtime(),
                    self.store.read(cx).profiles(),
                ) {
                    self.commands.refresh_profile(id);
                }
            }
            TrayRichAction::UpdateAllProfiles => {
                self.commands.refresh_all_profiles();
            }
        }
    }

    /// Gracefully closes the main window, shuts down the coordinator, and exits the app.
    pub fn quit_immediately(&mut self, cx: &mut Context<Self>) {
        self.perform_quit(cx);
    }

    fn perform_quit(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.main_window
            && cx
                .windows()
                .iter()
                .any(|w| w.window_id() == handle.window_id())
            && let Some(shell) = cx
                .try_global::<ActiveAppShell>()
                .and_then(|global| global.0.upgrade())
        {
            let sheet_host = shell.read(cx).sheet_host().clone();
            let weak_tray = cx.weak_entity();
            let allowed = handle
                .update(cx, |_, window, cx| {
                    let allowed = sheet_host.update(cx, |host, cx| {
                        host.request_close_or_defer(
                            move |_, cx| {
                                let _ = weak_tray.update(cx, |ctrl, cx| {
                                    ctrl.finish_quit(cx);
                                });
                            },
                            window,
                            cx,
                        )
                    });
                    if !allowed {
                        window.activate_window();
                    }
                    allowed
                })
                .unwrap_or(true);
            if !allowed {
                return;
            }
        }
        self.finish_quit(cx);
    }

    fn finish_quit(&mut self, cx: &mut Context<Self>) {
        self.quitting = true;
        self.pending_trim_task = None;
        self.pending_dynamic_flush_task = None;
        self.pending_dynamic_menu = None;
        self.hide_window(cx);
        let commands = self.commands.clone();
        let on_quit = Rc::clone(&self.on_quit);
        cx.spawn(async move |_, cx| {
            if let Err(err) = commands.shutdown().await {
                tracing::warn!(error = %err, "coordinator shutdown error during tray quit");
            }
            cx.update(|cx| on_quit(cx));
        })
        .detach();
    }

    fn schedule_idle_memory_trim(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let commands = self.commands.clone();
        self.pending_trim_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(IDLE_MEMORY_TRIM_DELAY).await;
                let _ = this.update(cx, |ctrl, cx| {
                    ctrl.pending_trim_task = None;
                    if !ctrl.quitting && cx.windows().is_empty() {
                        commands.trim_idle_memory();
                    }
                });
            },
        ));
    }

    fn handle_window_closed(&mut self, closed_id: gpui::WindowId, cx: &mut Context<Self>) {
        if self
            .main_window
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            self.main_window = None;
            self.route_watch = None;
            self.state.active_page = None;
            self.state.window_visible = false;
            self.push_tray_state();
            cx.notify();
        }
        if !self.quitting && cx.windows().is_empty() {
            self.schedule_idle_memory_trim(cx);
        }
    }

    fn sync_from_store(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let runtime = store.runtime();
        let settings = store.settings();
        let proxies = store.proxies();
        let profiles = store.profiles();
        let locale = settings.syncable.locale.as_str();
        let language = crate::i18n::AppLocale::from_config_str(locale).unwrap_or_default();
        let error = kernel_error(runtime, settings.local.service_mode_enabled);
        let state_changed = self.menu_inputs.locale != language
            || self.menu_inputs.mode != runtime.proxy_mode
            || self.state.system_proxy_enabled != runtime.system_proxy_enabled
            || self.state.tun_enabled != runtime.tun_enabled
            || self.state.kernel_error != error;
        if self.menu_inputs.locale != language {
            crate::i18n::apply_locale(locale);
            self.state.labels = tray_labels_for_locale(locale);
        }
        if state_changed {
            self.state.proxy_mode = proxy_mode_str(runtime.proxy_mode).to_owned();
            self.state.system_proxy_enabled = runtime.system_proxy_enabled;
            self.state.tun_enabled = runtime.tun_enabled;
            self.state.kernel_error = error;
        }
        let next = if self
            .menu_inputs
            .matches(runtime, profiles, proxies, language)
        {
            None
        } else {
            self.menu_inputs = MenuInputs::new(runtime, profiles, proxies, language);
            Some((
                build_dynamic_menu(runtime, profiles, proxies, locale),
                !proxies.delay_testing.is_empty(),
            ))
        };
        if state_changed {
            self.push_tray_state();
            cx.notify();
        }
        let Some((next_dynamic, is_delay_testing)) = next else {
            return;
        };
        self.sync_traffic_lease(self.menu_inputs.running, cx);

        let delay_test_just_finished = self.was_delay_testing && !is_delay_testing;
        self.was_delay_testing = is_delay_testing;

        let mut dynamic_pushed = false;
        if next_dynamic == self.dynamic_menu {
            self.pending_dynamic_menu = None;
            self.pending_dynamic_flush_task = None;
        } else if !is_delay_only_dynamic_change(&self.dynamic_menu, &next_dynamic) {
            // Structural changes (mode, profiles, group topology, selected node, labels) push
            // immediately so tray checkmarks never go stale.
            self.commit_dynamic_menu(next_dynamic);
            dynamic_pushed = true;
        } else if is_delay_testing {
            // Suppress high-frequency delay-only rebuilds during batch delay tests; a single flush
            // fires once `delay_testing` drains.
            self.pending_dynamic_menu = Some(next_dynamic);
            self.pending_dynamic_flush_task = None;
        } else if delay_test_just_finished
            || self.last_dynamic_push.elapsed() >= TRAY_DELAY_FLUSH_INTERVAL
        {
            self.commit_dynamic_menu(next_dynamic);
            dynamic_pushed = true;
        } else {
            self.pending_dynamic_menu = Some(next_dynamic);
            self.schedule_trailing_dynamic_flush(cx);
        }

        if !state_changed && dynamic_pushed {
            cx.notify();
        }
    }

    fn commit_dynamic_menu(&mut self, next_dynamic: TrayDynamicMenu) {
        self.pending_dynamic_menu = None;
        self.pending_dynamic_flush_task = None;
        self.dynamic_menu = next_dynamic;
        self.push_dynamic_menu();
        self.last_dynamic_push = Instant::now();
    }

    fn schedule_trailing_dynamic_flush(&mut self, cx: &mut Context<Self>) {
        if self.quitting || self.pending_dynamic_flush_task.is_some() {
            return;
        }
        let wait = TRAY_DELAY_FLUSH_INTERVAL.saturating_sub(self.last_dynamic_push.elapsed());
        self.pending_dynamic_flush_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |ctrl, cx| {
                    ctrl.pending_dynamic_flush_task = None;
                    if ctrl.quitting || ctrl.was_delay_testing {
                        return;
                    }
                    if let Some(pending) = ctrl.pending_dynamic_menu.take()
                        && pending != ctrl.dynamic_menu
                    {
                        ctrl.commit_dynamic_menu(pending);
                        cx.notify();
                    }
                });
            },
        ));
    }

    fn push_tray_state(&mut self) {
        if let Err(err) = self.backend.update_state(&self.state) {
            tracing::warn!(error = %err, "failed to update tray state");
        }
    }

    fn push_dynamic_menu(&mut self) {
        if let Err(err) = self.backend.update_dynamic_menu(&self.dynamic_menu) {
            tracing::warn!(error = %err, "failed to update dynamic tray menu");
        }
    }
}

/// Returns `true` when `current` and `next` differ exclusively in node `delay_ms` values (all
/// structural fields — profiles, group list, group selections, labels, and actions — are equal).
fn is_delay_only_dynamic_change(current: &TrayDynamicMenu, next: &TrayDynamicMenu) -> bool {
    if current == next {
        return false;
    }
    if current.pages != next.pages
        || current.pages_label != next.pages_label
        || current.profiles != next.profiles
        || current.omitted_profiles != next.omitted_profiles
        || current.omitted_groups != next.omitted_groups
        || current.profiles_label != next.profiles_label
        || current.outbound_label != next.outbound_label
        || current.proxies_label != next.proxies_label
        || current.omitted_label_template != next.omitted_label_template
        || current.copy_terminal_proxy_label != next.copy_terminal_proxy_label
        || current.show_copy_terminal_proxy != next.show_copy_terminal_proxy
        || current.restart_kernel_label != next.restart_kernel_label
        || current.show_restart_kernel != next.show_restart_kernel
        || current.more_label != next.more_label
        || current.more != next.more
        || current.outbound_groups.len() != next.outbound_groups.len()
    {
        return false;
    }
    current
        .outbound_groups
        .iter()
        .zip(&next.outbound_groups)
        .all(|(a, b)| {
            a.name == b.name
                && a.selected == b.selected
                && a.omitted_nodes == b.omitted_nodes
                && a.nodes.len() == b.nodes.len()
                && a.nodes
                    .iter()
                    .zip(&b.nodes)
                    .all(|(na, nb)| na.name == nb.name && na.active == nb.active)
        })
}

fn build_dynamic_menu(
    runtime: &RuntimeSlice,
    profiles: &ProfilesSlice,
    proxies: &ProxiesSlice,
    locale: &str,
) -> TrayDynamicMenu {
    let resolved = crate::i18n::AppLocale::from_config_str(locale)
        .unwrap_or_default()
        .as_config_str();

    let active_profile_id = runtime
        .active_profile_id
        .as_deref()
        .or(profiles.active_profile_id.as_deref());

    let (profile_indices, omitted_profiles) =
        bounded_tray_indices(&profiles.profiles, MAX_TRAY_PROFILES, |entry| {
            active_profile_id == Some(entry.id.as_str())
        });
    let profile_items: Vec<TrayProfileItem> = profile_indices
        .into_iter()
        .map(|idx| {
            let entry = &profiles.profiles[idx];
            TrayProfileItem {
                id: entry.id.clone(),
                name: entry.name.clone(),
                active: active_profile_id == Some(entry.id.as_str()),
            }
        })
        .collect();

    let label = |key: &str| rust_i18n::t!(key, locale = resolved).into_owned();
    let has_remote_active = active_remote_profile_id(runtime, profiles).is_some();
    let has_remote = profiles
        .profiles
        .iter()
        .any(|p| matches!(p.source, ProfileSource::Remote { .. }));
    let more_item = |action, key: &str, enabled| TrayMoreItem {
        action,
        label: label(key),
        enabled,
    };
    let more = vec![
        more_item(
            TrayRichAction::CloseAllConnections,
            "tray.close_connections",
            runtime.kernel_running,
        ),
        more_item(
            TrayRichAction::UpdateActiveProfile,
            "tray.update_profile",
            has_remote_active,
        ),
        more_item(
            TrayRichAction::UpdateAllProfiles,
            "tray.update_all_profiles",
            has_remote,
        ),
        more_item(TrayRichAction::OpenDataDir, "tray.open_data_dir", true),
        more_item(TrayRichAction::OpenLogsDir, "tray.open_logs_dir", true),
    ];

    let show_copy_terminal_proxy = true;
    let show_restart_kernel = true;

    let selected_groups = crate::bridge::proxy_groups::select_tray_selector_groups(
        &proxies.groups,
        runtime.proxy_mode,
    );
    let visible_group_count = selected_groups.len().min(MAX_TRAY_GROUPS);
    let omitted_groups = selected_groups.len().saturating_sub(visible_group_count);
    let visible_groups = &selected_groups[..visible_group_count];

    let profile_items_cost = if profile_items.is_empty() {
        0
    } else {
        1 + profile_items.len() + usize::from(omitted_profiles > 0)
    };
    let more_items_cost = if more.is_empty() { 0 } else { 1 + more.len() };
    let group_overhead = match visible_groups.len() {
        0 => 0,
        1 => 1 + usize::from(visible_groups[0].all.len() > MAX_TRAY_NODES_SINGLE_GROUP),
        n => {
            // Parent `Proxy Nodes` header + per-group header + worst-case per-group omitted note
            // + optional omitted-groups note.
            1 + n * 2 + usize::from(omitted_groups > 0)
        }
    };
    let pages: Vec<_> = route_registry()
        .iter()
        .map(|page| (page.id.to_owned(), label(page.route.label_key())))
        .collect();
    let reserved_items = 1
        + pages.len()
        + profile_items_cost
        + usize::from(show_copy_terminal_proxy)
        + usize::from(show_restart_kernel)
        + more_items_cost
        + group_overhead;
    let per_group_cap = adaptive_tray_nodes_per_group(visible_groups.len(), reserved_items);

    let outbound_groups: Vec<TrayOutboundGroup> = visible_groups
        .iter()
        .map(|group| {
            let (node_indices, omitted_nodes) =
                bounded_tray_indices(&group.all, per_group_cap, |node_name| {
                    group.now.as_deref() == Some(node_name.as_str())
                });
            let nodes = node_indices
                .into_iter()
                .map(|idx| {
                    let node_name = &group.all[idx];
                    let resolved_leaf =
                        crate::bridge::proxy_groups::resolve_group_leaf(node_name, &proxies.groups);
                    let delay_ms = resolved_leaf
                        .and_then(|leaf| proxies.nodes.get(leaf))
                        .or_else(|| proxies.nodes.get(node_name))
                        .and_then(|node| node.latest_delay_ms)
                        .filter(|&ms| ms > 0)
                        .map(u32::from);
                    TrayOutboundNodeItem {
                        name: node_name.clone(),
                        delay_ms,
                        active: group.now.as_deref() == Some(node_name.as_str()),
                    }
                })
                .collect();
            TrayOutboundGroup {
                name: group.name.clone(),
                selected: group.now.clone(),
                nodes,
                omitted_nodes,
            }
        })
        .collect();

    TrayDynamicMenu {
        pages,
        pages_label: label("tray.go_to"),
        profiles: profile_items,
        omitted_profiles,
        outbound_groups,
        omitted_groups,
        profiles_label: label("tray.profiles"),
        outbound_label: label("tray.outbound"),
        proxies_label: label("tray.proxies"),
        omitted_label_template: label("tray.omitted_items"),
        copy_terminal_proxy_label: label("tray.copy_terminal_proxy"),
        show_copy_terminal_proxy,
        restart_kernel_label: label("tray.restart_kernel"),
        show_restart_kernel,
        more_label: label("tray.more"),
        more,
    }
}

/// The kernel is down and the runtime reports an active fault (shown with the error tray icon).
fn kernel_error(runtime: &RuntimeSlice, service_mode_enabled: bool) -> bool {
    !runtime.kernel_running && runtime.active_fault(service_mode_enabled).is_some()
}

/// Active profile ID when it is a remote subscription (the only kind that can be updated).
fn active_remote_profile_id(runtime: &RuntimeSlice, profiles: &ProfilesSlice) -> Option<String> {
    let active = runtime
        .active_profile_id
        .as_deref()
        .or(profiles.active_profile_id.as_deref())?;
    profiles
        .profiles
        .iter()
        .find(|p| p.id == active && matches!(p.source, ProfileSource::Remote { .. }))
        .map(|p| p.id.clone())
}

/// Localized `up / down` speed line for the tray tooltip.
pub fn speed_tooltip_line(telemetry: &TelemetrySlice, locale: &str) -> String {
    let resolved = crate::i18n::AppLocale::from_config_str(locale)
        .unwrap_or_default()
        .as_config_str();
    rust_i18n::t!(
        "tray.speed",
        locale = resolved,
        up = format_throughput_bps(telemetry.upload_bps),
        down = format_throughput_bps(telemetry.download_bps)
    )
    .into_owned()
}

fn tray_labels_for_locale(locale: &str) -> TrayMenuLabels {
    let resolved = crate::i18n::AppLocale::from_config_str(locale)
        .unwrap_or_default()
        .as_config_str();
    TrayMenuLabels {
        show_window: rust_i18n::t!("tray.show_window", locale = resolved).into_owned(),
        hide_window: rust_i18n::t!("tray.hide_window", locale = resolved).into_owned(),
        mode_rule: rust_i18n::t!("tray.mode_rule", locale = resolved).into_owned(),
        mode_global: rust_i18n::t!("tray.mode_global", locale = resolved).into_owned(),
        mode_direct: rust_i18n::t!("tray.mode_direct", locale = resolved).into_owned(),
        system_proxy: rust_i18n::t!("tray.system_proxy", locale = resolved).into_owned(),
        tun_mode: rust_i18n::t!("tray.tun_mode", locale = resolved).into_owned(),
        quit: rust_i18n::t!("tray.quit", locale = resolved).into_owned(),
    }
}

const fn proxy_mode_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use verve_core::config::ProfileEntry;
    use verve_core::kernel::{ProxyGroup, ProxyGroupKind, ProxyNode};
    use verve_core::sys::{
        MAX_TRAY_NODES_PER_GROUP, MAX_TRAY_TOTAL_DYNAMIC_ITEMS, MIN_TRAY_NODES_PER_GROUP,
    };

    fn make_profiles(count: usize, active_idx: usize) -> ProfilesSlice {
        let mut profiles = ProfilesSlice::default();
        for i in 0..count {
            profiles.profiles.push(ProfileEntry {
                id: format!("p-{i}"),
                name: format!("Profile {i}"),
                file_name: format!("p-{i}.yaml"),
                source: ProfileSource::Local,
                merge_file_name: None,
                script_file_name: None,
            });
        }
        if active_idx < count {
            profiles.active_profile_id = Some(format!("p-{active_idx}"));
        }
        profiles
    }

    fn make_proxies(group_count: usize, nodes_per_group: usize, active_idx: usize) -> ProxiesSlice {
        let mut proxies = ProxiesSlice::default();
        for g in 0..group_count {
            let mut all = Vec::with_capacity(nodes_per_group);
            for i in 0..nodes_per_group {
                let name = format!("g{g}-node-{i}");
                proxies.nodes.insert(
                    name.clone(),
                    ProxyNode {
                        name: name.clone(),
                        protocol: "vless".into(),
                        udp: true,
                        latest_delay_ms: Some(((i + g) % 200 + 10) as u16),
                        delay_state: Default::default(),
                        delay_tested_at_unix_secs: None,
                        dialer_proxy: None,
                        alive: true,
                    },
                );
                all.push(name);
            }
            let active = all.get(active_idx).cloned();
            proxies.groups.push(ProxyGroup {
                name: format!("Group-{g}"),
                kind: ProxyGroupKind::Select,
                now: active,
                fixed: None,
                all,
                hidden: false,
                test_url: None,
            });
        }
        proxies
    }

    #[test]
    fn menu_inputs_track_only_dynamic_changes() {
        use crate::i18n::AppLocale::{EnUs, ZhCn};
        let mut profiles = make_profiles(3, 1);
        let mut proxies = make_proxies(2, 5, 1);
        let mut runtime = RuntimeSlice {
            proxy_mode: ProxyMode::Rule,
            ..Default::default()
        };
        let key = MenuInputs::new(&runtime, &profiles, &proxies, EnUs);
        let original = build_dynamic_menu(&runtime, &profiles, &proxies, "en-US");
        runtime.revision += 1;
        runtime.system_proxy_enabled = !runtime.system_proxy_enabled;
        runtime.tun_enabled = !runtime.tun_enabled;
        assert!(key.matches(&runtime, &profiles, &proxies, EnUs));
        assert_eq!(
            original,
            build_dynamic_menu(&runtime, &profiles, &proxies, "en-US")
        );
        assert!(!key.matches(&runtime, &profiles, &proxies, ZhCn));
        runtime.active_profile_id = Some("p-2".into());
        assert!(!key.matches(&runtime, &profiles, &proxies, EnUs));
        runtime.active_profile_id = None;
        runtime.kernel_running = !runtime.kernel_running;
        assert!(!key.matches(&runtime, &profiles, &proxies, EnUs));
        runtime.kernel_running = !runtime.kernel_running;
        runtime.proxy_mode = ProxyMode::Global;
        assert!(!key.matches(&runtime, &profiles, &proxies, EnUs));
        runtime.proxy_mode = ProxyMode::Rule;
        profiles.revision += 1;
        assert!(!key.matches(&runtime, &profiles, &proxies, EnUs));
        profiles.revision -= 1;
        proxies.revision += 1;
        assert!(!key.matches(&runtime, &profiles, &proxies, EnUs));
    }

    #[test]
    fn build_dynamic_menu_caps_single_group_and_profiles_preserving_active() {
        let profiles = make_profiles(45, 40);
        let proxies = make_proxies(1, 250, 200);
        let runtime = RuntimeSlice {
            proxy_mode: ProxyMode::Rule,
            active_profile_id: Some("p-40".into()),
            ..RuntimeSlice::default()
        };

        let menu = build_dynamic_menu(&runtime, &profiles, &proxies, "en-US");
        assert_eq!(menu.profiles.len(), MAX_TRAY_PROFILES);
        assert_eq!(menu.omitted_profiles, 15);
        assert!(menu.profiles.iter().any(|p| p.id == "p-40" && p.active));
        assert!(menu.show_copy_terminal_proxy);
        assert!(menu.show_restart_kernel);
        assert_eq!(menu.more.len(), 5);
        assert!(menu.total_dynamic_items() <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS);

        assert_eq!(menu.outbound_groups.len(), 1);
        assert_eq!(menu.omitted_groups, 0);
        let group = menu.primary_group().expect("primary group");
        assert_eq!(group.nodes.len(), MAX_TRAY_NODES_SINGLE_GROUP);
        assert_eq!(group.omitted_nodes, 200);
        assert!(
            group
                .nodes
                .iter()
                .any(|n| n.name == "g0-node-200" && n.active && n.delay_ms == Some(10))
        );
    }

    #[test]
    fn build_dynamic_menu_adaptive_quota_holds_for_5_and_20_groups() {
        let profiles = make_profiles(45, 40);
        let runtime = RuntimeSlice {
            proxy_mode: ProxyMode::Rule,
            active_profile_id: Some("p-40".into()),
            ..RuntimeSlice::default()
        };

        // 5 selector groups, 100 nodes each, active node past cap at index 95.
        let proxies_5 = make_proxies(5, 100, 95);
        let menu_5 = build_dynamic_menu(&runtime, &profiles, &proxies_5, "en-US");
        assert_eq!(menu_5.outbound_groups.len(), 5);
        assert_eq!(menu_5.omitted_groups, 0);
        assert!(
            menu_5.total_dynamic_items() <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS,
            "5-group total items {} exceeded 400",
            menu_5.total_dynamic_items()
        );
        for (g_idx, group) in menu_5.outbound_groups.iter().enumerate() {
            assert_eq!(group.nodes.len(), MAX_TRAY_NODES_PER_GROUP);
            assert_eq!(group.omitted_nodes, 100 - MAX_TRAY_NODES_PER_GROUP);
            let expected_active = format!("g{g_idx}-node-95");
            assert!(
                group
                    .nodes
                    .iter()
                    .any(|n| n.name == expected_active && n.active),
                "active node {expected_active} must never be truncated"
            );
        }

        // 20 selector groups, 100 nodes each, active node at index 99.
        let proxies_20 = make_proxies(20, 100, 99);
        let menu_20 = build_dynamic_menu(&runtime, &profiles, &proxies_20, "zh-CN");
        assert_eq!(menu_20.outbound_groups.len(), MAX_TRAY_GROUPS);
        assert_eq!(menu_20.omitted_groups, 4);
        assert_eq!(menu_20.proxies_label, "代理节点");
        assert_eq!(menu_20.format_omitted_label(4), "…（其余 4 项）");
        assert!(
            menu_20.total_dynamic_items() <= MAX_TRAY_TOTAL_DYNAMIC_ITEMS,
            "20-group total items {} exceeded 400",
            menu_20.total_dynamic_items()
        );
        for (g_idx, group) in menu_20.outbound_groups.iter().enumerate() {
            assert!(
                (MIN_TRAY_NODES_PER_GROUP..=MAX_TRAY_NODES_PER_GROUP).contains(&group.nodes.len()),
                "group {g_idx} node count {} outside {}..={}",
                group.nodes.len(),
                MIN_TRAY_NODES_PER_GROUP,
                MAX_TRAY_NODES_PER_GROUP
            );
            assert_eq!(group.omitted_nodes, 100 - group.nodes.len());
            let expected_active = format!("g{g_idx}-node-99");
            assert!(
                group
                    .nodes
                    .iter()
                    .any(|n| n.name == expected_active && n.active),
                "active node {expected_active} must never be truncated"
            );
        }
    }

    #[test]
    fn is_delay_only_dynamic_change_distinguishes_latency_from_structure() {
        let profiles = make_profiles(2, 0);
        let proxies = make_proxies(2, 5, 0);
        let runtime = RuntimeSlice {
            proxy_mode: ProxyMode::Rule,
            active_profile_id: Some("p-0".into()),
            ..RuntimeSlice::default()
        };
        let base = build_dynamic_menu(&runtime, &profiles, &proxies, "en-US");
        assert!(!is_delay_only_dynamic_change(&base, &base));

        let mut delay_changed = base.clone();
        delay_changed.outbound_groups[0].nodes[0].delay_ms = Some(123);
        assert!(is_delay_only_dynamic_change(&base, &delay_changed));

        let mut selection_changed = base.clone();
        selection_changed.outbound_groups[0].selected = Some("g0-node-1".into());
        selection_changed.outbound_groups[0].nodes[0].active = false;
        selection_changed.outbound_groups[0].nodes[1].active = true;
        assert!(!is_delay_only_dynamic_change(&base, &selection_changed));
    }
}
