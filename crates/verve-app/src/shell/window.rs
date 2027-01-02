//! Desktop window composition and window-scoped subscriptions.

mod actions;
mod alerts;
mod appearance;
mod geometry;
mod health;
mod kernel_menu;
mod navigation;
mod notifications;
mod palette;
mod title_bar;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::RouteId;
use crate::shell::sheet_host::{ConfirmDialogHost, ModalDialogHost, ShellHandle, SideSheetHost};
use crate::shell::shortcuts::{
    NavigateActivity, NavigateOverview, NavigateProfiles, NavigateProxies, NavigateSettings,
    OpenCommandPalette, SHELL_KEY_CONTEXT, ToggleSidebar, bind_shell_shortcuts,
};
use gpui::{
    AppContext, Context, Entity, FocusHandle, Global, InteractiveElement, IntoElement,
    ParentElement, Render, Styled, Subscription, WeakEntity, Window, div, px,
};
use gpui_material::{CommandPaletteState, Scaffold, SnackbarHost};
use verve_core::{DomainKind, RuntimeFault};
use verve_ui_kit::theme_tokens;

pub use actions::TopbarKernelAction;
pub(crate) use appearance::{
    build_theme_from_settings_with_contrast, effective_contrast, is_dark_window_appearance,
};
pub use geometry::{
    AppDataDir, clamp_window_size_to_display, default_main_window_options,
    default_main_window_options_with_size, resolve_saved_window_size,
};
pub(crate) use geometry::{LastWindowSize, persist_window_geometry};
pub use health::{
    resolve_health_indicator, resolve_health_indicator_for_mode, resolve_health_tooltip,
    resolve_health_tooltip_for_mode, resolve_runtime_alert_message,
    resolve_runtime_alert_message_for_mode, service_unavailable_in_service_mode,
};
use navigation::Outlet;
use title_bar::NavTabs;

const TITLE_BAR_HEIGHT_PX: f32 = 56.0;

/// Crate-internal global weak reference to the most recently mounted [`AppShell`],
/// allowing [`crate::shell::TrayController`] to surface a quit confirmation dialog
/// via `AppShell`'s scoped [`ConfirmDialogHost`] without creating reference cycles.
pub(crate) struct ActiveAppShell(pub(crate) WeakEntity<AppShell>);

impl Global for ActiveAppShell {}

/// Root view composing the title bar, active feature, overlays and notifications.
pub struct AppShell {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    outlet: Outlet,
    tabs: NavTabs,
    dismissed_alert_fault: Option<RuntimeFault>,
    alert_action_busy: bool,
    kernel_action_busy: bool,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
    command_palette: Entity<CommandPaletteState>,
    snackbar_host: Entity<SnackbarHost>,
    shell_handle: ShellHandle,
    focus_handle: FocusHandle,
    _store_sub: Subscription,
    _appearance_sub: Subscription,
    _command_palette_sub: Subscription,
    _notification_task: gpui::Task<()>,
}

impl AppShell {
    /// Mounts a fresh [`AppShell`] for a window.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_shell_shortcuts(cx);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let sheet_host = cx.new(|cx| SideSheetHost::with_top_inset(px(TITLE_BAR_HEIGHT_PX), cx));
        let confirm_host =
            cx.new(|cx| ConfirmDialogHost::with_top_inset(px(TITLE_BAR_HEIGHT_PX), cx));
        let modal_host = cx.new(|cx| ModalDialogHost::with_top_inset(px(TITLE_BAR_HEIGHT_PX), cx));
        let command_palette = cx.new(|cx| CommandPaletteState::new(window, cx));
        let command_palette_sub = cx.observe(&command_palette, |_, _, cx| cx.notify());
        let snackbar_host = cx.new(|_| SnackbarHost::default());

        geometry::install_close_handler(&commands, &sheet_host, window, cx);
        let shell_handle = Self::build_shell_handle(&sheet_host, &confirm_host, &modal_host, cx);
        let outlet = Outlet::new(&store, &commands, &shell_handle, cx);
        let tabs = NavTabs::new(cx);
        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, _, ev: &DomainChanged, window, cx| match ev.0 {
                DomainKind::Runtime => {
                    this.sync_dismissed_fault(cx);
                    this.maybe_auto_prompt_update(window, cx);
                    cx.notify();
                }
                DomainKind::Settings => {
                    this.sync_dismissed_fault(cx);
                    this.sync_settings(window.appearance(), cx);
                }
                DomainKind::Telemetry
                | DomainKind::Activity
                | DomainKind::Proxies
                | DomainKind::Profiles => {}
            },
        );

        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            this.sync_system_appearance(window.appearance(), cx);
        });

        let notification_task = notifications::listen(&commands, &snackbar_host, window, cx);
        let shell = Self {
            store,
            commands,
            outlet,
            tabs,
            dismissed_alert_fault: None,
            alert_action_busy: false,
            kernel_action_busy: false,
            sheet_host,
            confirm_host,
            modal_host,
            command_palette,
            snackbar_host,
            shell_handle,
            focus_handle,
            _store_sub: store_sub,
            _appearance_sub: appearance_sub,
            _command_palette_sub: command_palette_sub,
            _notification_task: notification_task,
        };
        shell.maybe_auto_prompt_update(window, cx);
        shell.maybe_notify_startup_hotkey_errors(cx);
        shell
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

    /// Returns the scoped [`SnackbarHost`] entity.
    pub fn snackbar_host(&self) -> &Entity<SnackbarHost> {
        &self.snackbar_host
    }

    /// Returns the underlying [`UiStore`] entity.
    pub fn store(&self) -> &Entity<UiStore> {
        &self.store
    }
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let runtime = self.store.read(cx).runtime().clone();

        let top_bar = self.render_top_nav_bar(&runtime, &tokens, window, cx);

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
        if let Some(alert_banner) = self.render_runtime_alert_banner(window, &runtime, &tokens, cx)
        {
            content_outlet = content_outlet.child(alert_banner);
        }

        content_outlet = content_outlet.child(self.outlet.element());

        let main_scaffold = Scaffold::new("verve-shell-scaffold", content_outlet)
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
            .on_action(
                cx.listener(|this, _: &crate::shell::OpenLocalProfile, window, cx| {
                    this.open_profile_import(true, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &NavigateActivity, window, cx| {
                this.navigate(RouteId::Activity, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NavigateSettings, window, cx| {
                this.navigate(RouteId::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.toggle_compact_nav(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.toggle_command_palette(window, cx);
            }))
            .flex()
            .flex_col()
            .bg(tokens.surface)
            .text_color(tokens.on_surface)
            .child(top_bar)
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
            .child(self.render_command_palette(&runtime, &tokens, cx))
    }
}
