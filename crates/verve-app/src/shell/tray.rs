//! Application-level system tray controller living independently of GPUI windows.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, ClipboardItem, Context, Entity, Subscription, WeakEntity, WindowHandle};
use gpui_base::Root;
use tokio::sync::mpsc;
use verve_core::config::ProfileSource;
use verve_core::kernel::{ProxyMode, TelemetryKind};
use verve_core::sys::{
    TrayAction, TrayBackend, TrayDynamicMenu, TrayMenuLabels, TrayMenuState, TrayMoreItem,
    TrayOutboundGroup, TrayOutboundNodeItem, TrayProfileItem, TrayRichAction,
};
use verve_core::{DomainKind, ProfilesSlice, ProxiesSlice, RuntimeSlice, TelemetrySlice};
use verve_ui_kit::format_throughput_bps;

use crate::bridge::{
    CommandDispatcher, DomainChanged, LOOPBACK_PROXY_HOST, TerminalShell, UiStore,
    UiTelemetryLease, format_terminal_proxy_command,
};
use crate::shell::os_open::open_path;
use crate::shell::sheet_host::ConfirmDialogSpec;
use crate::shell::window::ActiveAppShell;

const IDLE_MEMORY_TRIM_DELAY: Duration = Duration::from_millis(300);
/// Minimum interval between two tray tooltip speed updates.
pub const TRAY_SPEED_TOOLTIP_INTERVAL: Duration = Duration::from_secs(2);

/// Factory opening a fresh main [`crate::shell::AppShell`] window asynchronously.
pub type WindowOpener = Rc<dyn Fn(&mut App) -> gpui::Task<gpui::Result<WindowHandle<Root>>>>;

/// Callback invoked when the user triggers Quit from the system tray.
pub type QuitCallback = Rc<dyn Fn(&mut App)>;

/// Application-level tray controller managing menu state, dynamic submenus, window visibility,
/// and tray actions.
///
/// Survives closing the main GPUI window so Verve stays resident in the system tray and can
/// recreate the window on demand from the latest [`UiStore`] state.
pub struct TrayController {
    backend: Box<dyn TrayBackend>,
    state: TrayMenuState,
    dynamic_menu: TrayDynamicMenu,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    main_window: Option<WindowHandle<Root>>,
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
        let (
            initial_runtime,
            initial_profiles,
            initial_proxies,
            initial_locale,
            initial_service_mode,
        ) = {
            let store_ref = store.read(cx);
            let settings = store_ref.settings();
            (
                store_ref.runtime().clone(),
                store_ref.profiles().clone(),
                store_ref.proxies().clone(),
                settings.syncable.locale.clone(),
                settings.local.service_mode_enabled,
            )
        };
        crate::i18n::apply_locale(&initial_locale);

        let initial_state = TrayMenuState {
            window_visible: false,
            proxy_mode: proxy_mode_str(initial_runtime.proxy_mode).to_owned(),
            system_proxy_enabled: initial_runtime.system_proxy_enabled,
            tun_enabled: initial_runtime.tun_enabled,
            kernel_error: kernel_error(&initial_runtime, initial_service_mode),
            labels: tray_labels_for_locale(&initial_locale),
        };
        let initial_dynamic = build_dynamic_menu(
            &initial_runtime,
            &initial_profiles,
            &initial_proxies,
            &initial_locale,
        );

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
            dynamic_menu: initial_dynamic,
            store,
            commands,
            main_window: None,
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
        controller.sync_traffic_lease(&initial_runtime, cx);
        controller
    }

    /// Returns the speed line currently shown under the tray tooltip (empty when stopped).
    pub fn tooltip_detail(&self) -> &str {
        &self.tooltip_detail
    }

    /// Whether the tray holds its own traffic telemetry lease (only while the kernel runs).
    pub fn holds_traffic_lease(&self) -> bool {
        self.traffic_lease.is_some()
    }

    /// Keeps a traffic stream open while the kernel runs so the tooltip speed stays live even
    /// when no window is open; released as soon as the kernel stops.
    fn sync_traffic_lease(&mut self, runtime: &RuntimeSlice, cx: &mut Context<Self>) {
        if runtime.kernel_running {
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
        let locale = store.settings().syncable.locale.clone();
        let detail = speed_tooltip_line(store.telemetry(), &locale);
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
    pub fn active_window(&self) -> Option<WindowHandle<Root>> {
        self.main_window
    }

    /// Attaches an externally opened main window and updates `window_visible = true`.
    pub fn attach_window(&mut self, handle: WindowHandle<Root>, cx: &mut Context<Self>) {
        self.pending_trim_task = None;
        self.main_window = Some(handle);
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
    ) -> gpui::Task<gpui::Result<WindowHandle<Root>>> {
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
        window_handle: WindowHandle<Root>,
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

    /// Closes the main window if currently open, leaving the app resident in the tray.
    pub fn hide_window(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.main_window.take() {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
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
            TrayAction::ToggleWindow => {
                let is_open = self
                    .main_window
                    .is_some_and(|h| cx.windows().iter().any(|w| w.window_id() == h.window_id()));
                if is_open {
                    self.hide_window(cx);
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

    /// Processes a rich dynamic [`TrayRichAction`] (profile switch, outbound switch, kernel restart).
    pub fn handle_rich_action(&mut self, action: TrayRichAction, cx: &mut Context<Self>) {
        match action {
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
                let port = self.store.read(cx).runtime().mixed_port;
                let command = format_terminal_proxy_command(
                    TerminalShell::default_for_platform(),
                    LOOPBACK_PROXY_HOST,
                    port,
                );
                cx.write_to_clipboard(ClipboardItem::new_string(command));
                self.commands
                    .notify_info(rust_i18n::t!("tray.terminal_proxy_copied").into_owned());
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
        self.quitting = true;
        self.pending_trim_task = None;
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
            self.state.window_visible = false;
            self.push_tray_state();
            cx.notify();
        }
        if !self.quitting && cx.windows().is_empty() {
            self.schedule_idle_memory_trim(cx);
        }
    }

    fn sync_from_store(&mut self, cx: &mut Context<Self>) {
        let (runtime, profiles, proxies, locale, service_mode_enabled) = {
            let store_ref = self.store.read(cx);
            let settings = store_ref.settings();
            (
                store_ref.runtime().clone(),
                store_ref.profiles().clone(),
                store_ref.proxies().clone(),
                settings.syncable.locale.clone(),
                settings.local.service_mode_enabled,
            )
        };

        crate::i18n::apply_locale(&locale);

        let next_state = TrayMenuState {
            window_visible: self.state.window_visible,
            proxy_mode: proxy_mode_str(runtime.proxy_mode).to_owned(),
            system_proxy_enabled: runtime.system_proxy_enabled,
            tun_enabled: runtime.tun_enabled,
            kernel_error: kernel_error(&runtime, service_mode_enabled),
            labels: tray_labels_for_locale(&locale),
        };
        self.sync_traffic_lease(&runtime, cx);
        let next_dynamic = build_dynamic_menu(&runtime, &profiles, &proxies, &locale);

        let state_changed = next_state != self.state;
        let dynamic_changed = next_dynamic != self.dynamic_menu;

        if state_changed {
            self.state = next_state;
            self.push_tray_state();
        }
        if dynamic_changed {
            self.dynamic_menu = next_dynamic;
            self.push_dynamic_menu();
        }
        if state_changed || dynamic_changed {
            cx.notify();
        }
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

    let profile_items = profiles
        .profiles
        .iter()
        .map(|entry| TrayProfileItem {
            id: entry.id.clone(),
            name: entry.name.clone(),
            active: active_profile_id == Some(entry.id.as_str()),
        })
        .collect();

    let primary_group = crate::bridge::proxy_groups::select_primary_selector_group(
        &proxies.groups,
        runtime.proxy_mode,
    )
    .map(|group| {
        let nodes = group
            .all
            .iter()
            .map(|node_name| {
                let delay_ms = proxies
                    .nodes
                    .get(node_name)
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
        }
    });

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
            TrayRichAction::CopyTerminalProxyCommand,
            "tray.copy_terminal_proxy",
            true,
        ),
        more_item(TrayRichAction::RestartKernel, "tray.restart_kernel", true),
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

    TrayDynamicMenu {
        profiles: profile_items,
        primary_group,
        profiles_label: label("tray.profiles"),
        outbound_label: label("tray.outbound"),
        restart_kernel_label: label("tray.restart_kernel"),
        show_restart_kernel: false,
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
