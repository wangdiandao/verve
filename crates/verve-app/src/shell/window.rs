//! Main desktop application window root ([`AppShell`]) implementing Concept C's
//! Zero-Sidebar Top Expressive Navigation Bar shell.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, AnyElement, App, AppContext, Bounds, ClipboardItem, Context, Entity,
    FocusHandle, Global, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    Role, SharedString, StatefulInteractiveElement, Styled, Subscription, WeakEntity, Window,
    WindowAppearance, WindowBounds, WindowOptions, canvas, div, px, size,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::foundation::{animate, current_material_theme};
use gpui_material::theme::{CornerShape, MotionKind, MotionSpeed};
use gpui_material::window_chrome::{
    CaptionButtonLabels, ChromePlatform, TitleBar, TitleBarColors,
    title_bar_window_options_with_height,
};
use gpui_material::{
    Banner, BannerColors, Button, CommandGroup, CommandItem, CommandPalette, CommandPaletteState,
    ControlSize, IconName, MaterialTheme, MenuItem, Scaffold, SemanticTone, Snackbar, SnackbarHost,
    SnackbarId, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::LocalMachineConfig;
use verve_core::kernel::ProxyMode;
use verve_core::{
    CoreError, DomainKind, GeoDataState, KernelRecoveryState, RecoveryAction, RuntimeFault,
    RuntimeFaultCode, RuntimeSlice, ServiceControlAction, SettingsSlice, TunUnavailableReason,
};
use verve_ui_kit::{
    AppearanceMode, ContrastLevel, DEFAULT_SEED_ARGB, EditorialSplitButton, KernelHealthState,
    MorphLoader, SharedAxisTransition, ThemeTokens, UiDensity, VerveLogoMark, apply_theme,
    build_material_theme_with_options, theme_tokens,
};

use crate::bridge::{
    CommandDispatcher, DomainChanged, LOOPBACK_PROXY_HOST, TerminalShell, ToastAction,
    ToastNotification, UiStore, coalesce_toast_backlog, format_terminal_proxy_command,
};
use crate::features::activity::ActivityView;
use crate::features::overview::OverviewView;
use crate::features::profiles::ProfilesView;
use crate::features::proxies::ProxiesView;
use crate::features::settings::{
    Field as SettingsField, SettingsCategory, SettingsTarget, SettingsView,
};
use crate::shell::nav::{RouteId, route_registry, symbol_icon};
use crate::shell::sheet_host::{
    ConfirmDialogHost, ConfirmDialogSpec, ModalDialogHost, ShellHandle, SideSheetHost,
};
use crate::shell::shortcuts::{
    NavigateActivity, NavigateOverview, NavigateProfiles, NavigateProxies, NavigateSettings,
    OpenCommandPalette, SHELL_KEY_CONTEXT, ToggleSidebar, bind_shell_shortcuts,
};
use crate::shell::update_dialog::{
    AutoUpdatePromptedVersion, open_update_dialog, should_auto_prompt_update,
};

const TITLE_BAR_HEIGHT_PX: f32 = 56.0;
const DEFAULT_WINDOW_WIDTH_PX: f32 = 1080.0;
const DEFAULT_WINDOW_HEIGHT_PX: f32 = 720.0;
const MIN_WINDOW_WIDTH_PX: f32 = 760.0;
const MIN_WINDOW_HEIGHT_PX: f32 = 520.0;
const MAX_WINDOW_WIDTH_PX: f32 = 3840.0;
const MAX_WINDOW_HEIGHT_PX: f32 = 2160.0;
const DISPLAY_FIT_MARGIN_X_PX: f32 = 32.0;
const DISPLAY_FIT_MARGIN_Y_PX: f32 = 64.0;
const COMPACT_NAV_BREAKPOINT_PX: f32 = 840.0;
const COMPACT_BRAND_BREAKPOINT_PX: f32 = 900.0;
const COMPACT_SPLIT_BREAKPOINT_PX: f32 = 960.0;
const INFO_SNACKBAR_TIMEOUT: Duration = Duration::from_millis(2500);
const ERROR_SNACKBAR_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct NavPillMetrics {
    locale: Option<crate::i18n::AppLocale>,
    compact: Option<bool>,
    track_origin_x: Option<f32>,
    tab_bounds: [Option<(f32, f32)>; 5],
    last_active_rect: Option<(f32, f32)>,
}

impl NavPillMetrics {
    fn sync_layout_key(&mut self, locale: crate::i18n::AppLocale, compact: bool) {
        if self.locale != Some(locale) || self.compact != Some(compact) {
            self.locale = Some(locale);
            self.compact = Some(compact);
            self.track_origin_x = None;
            self.tab_bounds = [None; 5];
            self.last_active_rect = None;
        }
    }

    fn active_rect(&self, index: usize) -> Option<(f32, f32)> {
        let track_x = self.track_origin_x?;
        let (tab_x, tab_w) = self.tab_bounds.get(index).copied().flatten()?;
        if !tab_w.is_finite() || tab_w <= 0.0 {
            return None;
        }
        Some(((tab_x - track_x).max(0.0), tab_w))
    }
}

const fn route_index(route: RouteId) -> usize {
    match route {
        RouteId::Overview => 0,
        RouteId::Proxies => 1,
        RouteId::Profiles => 2,
        RouteId::Activity => 3,
        RouteId::Settings => 4,
    }
}

const fn route_for_index(index: usize) -> RouteId {
    match index % 5 {
        0 => RouteId::Overview,
        1 => RouteId::Proxies,
        2 => RouteId::Profiles,
        3 => RouteId::Activity,
        _ => RouteId::Settings,
    }
}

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

/// Clamps logical `(width, height)` to fit within `display_bounds` (leaving a small margin for
/// OS taskbars/docks) while respecting `MIN_WINDOW_WIDTH_PX` / `MIN_WINDOW_HEIGHT_PX`.
pub fn clamp_window_size_to_display(
    width: f32,
    height: f32,
    display_bounds: Option<Bounds<gpui::Pixels>>,
) -> (f32, f32) {
    let (max_w, max_h) = match display_bounds {
        Some(bounds) => {
            let disp_w = f32::from(bounds.size.width);
            let disp_h = f32::from(bounds.size.height);
            let fit_w = if disp_w.is_finite() && disp_w > 0.0 {
                (disp_w - DISPLAY_FIT_MARGIN_X_PX).clamp(MIN_WINDOW_WIDTH_PX, MAX_WINDOW_WIDTH_PX)
            } else {
                MAX_WINDOW_WIDTH_PX
            };
            let fit_h = if disp_h.is_finite() && disp_h > 0.0 {
                (disp_h - DISPLAY_FIT_MARGIN_Y_PX).clamp(MIN_WINDOW_HEIGHT_PX, MAX_WINDOW_HEIGHT_PX)
            } else {
                MAX_WINDOW_HEIGHT_PX
            };
            (fit_w, fit_h)
        }
        None => (MAX_WINDOW_WIDTH_PX, MAX_WINDOW_HEIGHT_PX),
    };
    (
        width.clamp(MIN_WINDOW_WIDTH_PX, max_w),
        height.clamp(MIN_WINDOW_HEIGHT_PX, max_h),
    )
}

/// Persists the current windowed (restore) geometry of `window` both into the in-memory
/// [`LastWindowSize`] global and `local.toml` via `commands`.
pub(crate) fn persist_window_geometry(window: &Window, commands: &CommandDispatcher, cx: &mut App) {
    let restore = window.window_bounds().get_bounds().size;
    let width = f32::from(restore.width).round().max(MIN_WINDOW_WIDTH_PX) as u32;
    let height = f32::from(restore.height).round().max(MIN_WINDOW_HEIGHT_PX) as u32;
    if width >= MIN_WINDOW_WIDTH_PX as u32 && height >= MIN_WINDOW_HEIGHT_PX as u32 {
        cx.set_global(LastWindowSize(Some((width, height))));
        commands.set_window_geometry(width, height);
    }
}

/// Returns [`WindowOptions`] configured for Verve's 56px client-drawn top navigation bar,
/// optionally restoring persisted logical window dimensions clamped to the active/primary display.
pub fn default_main_window_options_with_size(
    cx: &App,
    saved_size: Option<(u32, u32)>,
) -> WindowOptions {
    let (raw_w, raw_h) = saved_size
        .map(|(w, h)| (w as f32, h as f32))
        .unwrap_or((DEFAULT_WINDOW_WIDTH_PX, DEFAULT_WINDOW_HEIGHT_PX));
    let display_bounds = cx
        .primary_display()
        .or_else(|| cx.displays().into_iter().next())
        .map(|display| display.bounds());
    let (width, height) = clamp_window_size_to_display(raw_w, raw_h, display_bounds);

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

/// Returns default [`WindowOptions`] configured for Verve's 56px client-drawn top navigation bar.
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

/// One-time per-session guard ensuring startup global hotkey registration failures emit at most
/// one toast on the first window open (closing/reopening the main window does not repeat it).
struct StartupHotkeyErrorsNotified;

impl Global for StartupHotkeyErrorsNotified {}

/// Returns `true` when `appearance` represents a dark OS window appearance.
pub(crate) const fn is_dark_window_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Builds the active [`MaterialTheme`] from `settings` and the host window `appearance`
/// at [`ContrastLevel::Standard`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_theme_from_settings(
    settings: &SettingsSlice,
    appearance: WindowAppearance,
) -> MaterialTheme {
    build_theme_from_settings_with_contrast(settings, appearance, ContrastLevel::Standard)
}

pub(crate) fn effective_contrast(settings: &SettingsSlice, system: ContrastLevel) -> ContrastLevel {
    if settings.local.high_contrast {
        ContrastLevel::High
    } else {
        system
    }
}

/// Builds the active [`MaterialTheme`] from `settings`, the host window `appearance`,
/// and the resolved accessibility [`ContrastLevel`].
pub(crate) fn build_theme_from_settings_with_contrast(
    settings: &SettingsSlice,
    appearance: WindowAppearance,
    contrast: ContrastLevel,
) -> MaterialTheme {
    let mode = AppearanceMode::from_config_str(&settings.syncable.theme_mode)
        .unwrap_or(AppearanceMode::System);
    let density = UiDensity::from_config_str(&settings.local.ui_density).unwrap_or_default();
    build_material_theme_with_options(
        mode,
        settings
            .syncable
            .theme_seed_color
            .or(Some(DEFAULT_SEED_ARGB)),
        is_dark_window_appearance(appearance),
        density,
        effective_contrast(settings, contrast),
    )
}

/// Root window view hosting Concept C's zero-sidebar Top Expressive Navigation Bar,
/// full-width editorial feature outlet, floating detached side sheet, modal/confirm dialogs,
/// and error Snackbar.
pub struct AppShell {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    active_route: RouteId,
    active_view: ActiveRouteView,
    compact_nav: bool,
    nav_metrics: Rc<RefCell<NavPillMetrics>>,
    nav_tab_focus: [FocusHandle; 5],
    nav_transition_direction: i8,
    nav_transition_seq: u64,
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
    _error_task: gpui::Task<()>,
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

        let commands_for_close = commands.clone();
        let sheet_host_for_close = sheet_host.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let commands_deferred = commands_for_close.clone();
            let allowed = sheet_host_for_close
                .update(cx, |host, cx| {
                    host.request_close_or_defer(
                        move |window, cx| {
                            persist_window_geometry(window, &commands_deferred, cx);
                            window.remove_window();
                        },
                        window,
                        cx,
                    )
                })
                .unwrap_or(true);
            if !allowed {
                return false;
            }
            // Persist the restore (windowed) size, not the maximized/fullscreen viewport, so the
            // next launch never opens as a giant "windowed" window.
            persist_window_geometry(window, &commands_for_close, cx);
            true
        });

        let weak_shell = cx.weak_entity();
        let weak_shell_proxy = weak_shell.clone();
        let weak_shell_profile = weak_shell.clone();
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
        )
        .with_profile_navigator(move |profile_id, window, cx| {
            let _ = weak_shell_profile.update(cx, |shell, cx| {
                shell.navigate_to_profile(profile_id, window, cx);
            });
        });

        let initial_route = RouteId::Overview;
        let active_view =
            Self::build_route_view(initial_route, &store, &commands, &shell_handle, cx);
        let nav_tab_focus = std::array::from_fn(|_| cx.focus_handle());

        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, store, ev: &DomainChanged, window, cx| match ev.0 {
                DomainKind::Runtime => {
                    let (runtime, service_mode) = {
                        let s = store.read(cx);
                        (s.runtime().clone(), s.settings().local.service_mode_enabled)
                    };
                    let current_fault = runtime.active_fault(service_mode);
                    if this.dismissed_alert_fault != current_fault {
                        this.dismissed_alert_fault = None;
                    }
                    this.maybe_auto_prompt_update(window, cx);
                    cx.notify();
                }
                DomainKind::Settings => {
                    let (runtime, settings) = {
                        let s = store.read(cx);
                        (s.runtime().clone(), s.settings().clone())
                    };
                    let current_fault = runtime.active_fault(settings.local.service_mode_enabled);
                    if this.dismissed_alert_fault != current_fault {
                        this.dismissed_alert_fault = None;
                    }
                    let contrast = gpui_material::current_contrast(cx);
                    apply_theme(
                        build_theme_from_settings_with_contrast(
                            &settings,
                            window.appearance(),
                            contrast,
                        ),
                        cx,
                    );
                    crate::i18n::apply_locale(&settings.syncable.locale);
                    crate::i18n::sync_editor_labels(cx);
                    crate::i18n::sync_material_strings(cx);
                    this.notify_theme_dependents(cx);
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

        let toast_rx = commands.subscribe_toasts();
        let profile_focus_rx = commands.subscribe_profile_focus();
        let toast_commands = commands.clone();
        let snackbar_weak = snackbar_host.downgrade();
        let weak_shell_focus = cx.weak_entity();
        let error_task = window.spawn(cx, async move |cx| {
            // Replay the latest (coalesced) notifications raised while no window was open, e.g.
            // failures of tray actions while Verve lived only in the tray.
            let mut backlog = Vec::new();
            while let Ok(toast) = toast_rx.try_recv() {
                backlog.push(toast);
            }
            let mut active_error_id: Option<SnackbarId> = None;
            for toast in coalesce_toast_backlog(backlog) {
                let updated = cx.update(|window, cx| {
                    let _ = snackbar_weak.update(cx, |host, cx| {
                        dispatch_toast_snackbar_with_commands(
                            host,
                            toast,
                            Some((&toast_commands, &weak_shell_focus)),
                            &mut active_error_id,
                            window,
                            cx,
                        );
                    });
                });
                if updated.is_err() {
                    return;
                }
            }

            // Drain any pending focus request queued before the window opened (e.g. cold-start
            // deep-link import).
            let mut latest_pending_focus: Option<String> = None;
            while let Ok(profile_id) = profile_focus_rx.try_recv() {
                latest_pending_focus = Some(profile_id);
            }
            if let Some(profile_id) = latest_pending_focus
                && cx
                    .update(|window, cx| {
                        let _ = weak_shell_focus.update(cx, |shell, cx| {
                            shell.navigate_to_profile(profile_id, window, cx);
                        });
                    })
                    .is_err()
            {
                return;
            }

            // Host both MPMC receivers inside the shell-owned task so closing the window drops
            // and cancels both listeners immediately without leaving zombie consumers behind.
            loop {
                tokio::select! {
                    toast = toast_rx.recv() => {
                        let Ok(toast) = toast else { break; };
                        let updated = cx.update(|window, cx| {
                            let _ = snackbar_weak.update(cx, |host, cx| {
                                dispatch_toast_snackbar_with_commands(
                                    host,
                                    toast,
                                    Some((&toast_commands, &weak_shell_focus)),
                                    &mut active_error_id,
                                    window,
                                    cx,
                                );
                            });
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    focus = profile_focus_rx.recv() => {
                        let Ok(profile_id) = focus else { break; };
                        let updated = cx.update(|window, cx| {
                            let _ = weak_shell_focus.update(cx, |shell, cx| {
                                shell.navigate_to_profile(profile_id, window, cx);
                            });
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let shell = Self {
            store,
            commands,
            active_route: initial_route,
            active_view,
            compact_nav: false,
            nav_metrics: Rc::new(RefCell::new(NavPillMetrics::default())),
            nav_tab_focus,
            nav_transition_direction: 0,
            nav_transition_seq: 0,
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
            _error_task: error_task,
        };
        shell.maybe_auto_prompt_update(window, cx);
        shell.maybe_notify_startup_hotkey_errors(cx);
        shell
    }

    fn maybe_notify_startup_hotkey_errors(&self, cx: &mut Context<Self>) {
        if cx.has_global::<StartupHotkeyErrorsNotified>() {
            return;
        }
        let count = self
            .store
            .read(cx)
            .settings()
            .hotkey_registration_errors
            .len();
        if count == 0 {
            return;
        }
        cx.set_global(StartupHotkeyErrorsNotified);
        self.commands.notify_error(
            rust_i18n::t!(
                "settings.hotkeys.startup_registration_failed_toast",
                count = count
            )
            .into_owned(),
        );
    }

    /// Synchronizes the active [`MaterialTheme`] with a changed OS window `appearance`
    /// when `syncable.theme_mode` is set to `"system"`, and refreshes OS high-contrast state.
    pub fn sync_system_appearance(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        let prev_contrast = gpui_material::current_contrast(cx);
        let contrast = gpui_material::sync_system_contrast(cx);
        let settings = self.store.read(cx).settings().clone();
        let mode = AppearanceMode::from_config_str(&settings.syncable.theme_mode)
            .unwrap_or(AppearanceMode::System);
        if mode != AppearanceMode::System && contrast == prev_contrast {
            return;
        }
        apply_theme(
            build_theme_from_settings_with_contrast(&settings, appearance, contrast),
            cx,
        );
        self.notify_theme_dependents(cx);
    }

    fn notify_theme_dependents(&self, cx: &mut Context<Self>) {
        self.active_view.notify(cx);
        self.sheet_host.update(cx, |_, cx| cx.notify());
        self.confirm_host.update(cx, |_, cx| cx.notify());
        self.modal_host.update(cx, |_, cx| cx.notify());
        cx.notify();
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

    /// Returns `true` when the top navigation bar is in compact (icon-only) mode.
    pub fn is_compact_nav(&self) -> bool {
        self.compact_nav
    }

    /// Toggles the top navigation bar between full (icon + label) and compact (icon-only) pills.
    pub fn toggle_compact_nav(&mut self, cx: &mut Context<Self>) {
        self.compact_nav = !self.compact_nav;
        cx.notify();
    }

    /// Switches the active route, consulting any open side sheet's `before_close` guard first so
    /// unsaved drafts prompt before discarding.
    pub fn navigate(&mut self, route: RouteId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_route == route {
            return;
        }
        let weak = cx.weak_entity();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |window, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.apply_navigate(route, window, cx);
                    });
                },
                window,
                cx,
            )
        });
        if allowed {
            self.apply_navigate(route, window, cx);
        }
    }

    fn open_profile_import(&mut self, local: bool, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |window, cx| {
                    let _ =
                        weak.update(cx, |this, cx| this.apply_profile_import(local, window, cx));
                },
                window,
                cx,
            )
        });
        if allowed {
            self.apply_profile_import(local, window, cx);
        }
    }

    fn apply_profile_import(&mut self, local: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_navigate(RouteId::Profiles, window, cx);
        if let ActiveRouteView::Profiles(view) = &self.active_view {
            view.update(cx, |profiles, cx| {
                if local {
                    profiles.open_new_local_sheet(window, cx);
                } else {
                    profiles.focus_subscription_input(window, cx);
                }
            });
        }
    }

    fn apply_navigate(&mut self, route: RouteId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_route == route {
            return;
        }
        let _ = window;
        let prev_route = self.active_route;
        self.active_route = route;
        self.active_view =
            Self::build_route_view(route, &self.store, &self.commands, &self.shell_handle, cx);
        self.record_route_transition(prev_route, route);
        cx.notify();
    }

    fn record_route_transition(&mut self, from: RouteId, to: RouteId) {
        self.nav_transition_direction = match route_index(to).cmp(&route_index(from)) {
            Ordering::Greater => 1,
            Ordering::Less => -1,
            Ordering::Equal => 0,
        };
        self.nav_transition_seq = self.nav_transition_seq.wrapping_add(1).max(1);
    }

    /// Navigates to [`RouteId::Proxies`] and expands, highlights, and scrolls to `group_name`,
    /// consulting any open side sheet's `before_close` guard first.
    pub fn navigate_to_proxy_group(
        &mut self,
        group_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group_name = group_name.into();
        let deferred_group = group_name.clone();
        let weak = cx.weak_entity();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |window, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.apply_navigate_to_proxy_group(deferred_group, window, cx);
                    });
                },
                window,
                cx,
            )
        });
        if allowed {
            self.apply_navigate_to_proxy_group(group_name, window, cx);
        }
    }

    fn apply_navigate_to_proxy_group(
        &mut self,
        group_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_route != RouteId::Proxies {
            let prev_route = self.active_route;
            self.active_route = RouteId::Proxies;
            self.active_view = Self::build_route_view(
                RouteId::Proxies,
                &self.store,
                &self.commands,
                &self.shell_handle,
                cx,
            );
            self.record_route_transition(prev_route, RouteId::Proxies);
        }
        if let ActiveRouteView::Proxies(view) = &self.active_view {
            view.update(cx, |proxies, cx| {
                proxies.focus_group(&group_name, window, cx);
            });
        }
        cx.notify();
    }

    /// Navigates to [`RouteId::Profiles`] and highlights `profile_id`, consulting any open side
    /// sheet's `before_close` guard first.
    pub fn navigate_to_profile(
        &mut self,
        profile_id: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile_id = profile_id.into();
        let deferred_id = profile_id.clone();
        let weak = cx.weak_entity();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |window, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.apply_navigate_to_profile(deferred_id, window, cx);
                    });
                },
                window,
                cx,
            )
        });
        if allowed {
            self.apply_navigate_to_profile(profile_id, window, cx);
        }
    }

    fn apply_navigate_to_profile(
        &mut self,
        profile_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_route != RouteId::Profiles {
            let prev_route = self.active_route;
            self.active_route = RouteId::Profiles;
            self.active_view = Self::build_route_view(
                RouteId::Profiles,
                &self.store,
                &self.commands,
                &self.shell_handle,
                cx,
            );
            self.record_route_transition(prev_route, RouteId::Profiles);
        }
        if let ActiveRouteView::Profiles(view) = &self.active_view {
            view.update(cx, |profiles, cx| {
                profiles.focus_profile(&profile_id, window, cx);
            });
        }
        cx.notify();
    }

    /// Returns the active [`ProfilesView`] entity when mounted on [`RouteId::Profiles`].
    pub fn active_profiles_view(&self) -> Option<Entity<ProfilesView>> {
        match &self.active_view {
            ActiveRouteView::Profiles(view) => Some(view.clone()),
            _ => None,
        }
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

    /// Returns the mounted settings page, including its local drafts.
    pub fn active_settings_view(&self) -> Option<Entity<SettingsView>> {
        match &self.active_view {
            ActiveRouteView::Settings(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Navigates to [`RouteId::Settings`] and selects `category`, consulting any open side
    /// sheet's `before_close` guard first.
    pub fn navigate_to_settings_category(
        &mut self,
        category: SettingsCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_settings(SettingsTarget::Category(category), window, cx);
    }

    fn navigate_settings(
        &mut self,
        target: SettingsTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |_, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.apply_settings_navigation(target, cx);
                    });
                },
                window,
                cx,
            )
        });
        if allowed {
            self.apply_settings_navigation(target, cx);
        }
    }

    fn apply_settings_navigation(&mut self, target: SettingsTarget, cx: &mut Context<Self>) {
        if self.active_route != RouteId::Settings {
            let prev_route = self.active_route;
            self.active_route = RouteId::Settings;
            let store = self.store.clone();
            let commands = self.commands.clone();
            let shell = self.shell_handle.clone();
            self.active_view = ActiveRouteView::Settings(cx.new(|cx| {
                SettingsView::with_category(store, commands, shell, target.category(), cx)
            }));
            self.record_route_transition(prev_route, RouteId::Settings);
        }
        if let Some(view) = self.active_settings_view() {
            view.update(cx, |settings, cx| settings.reveal(target, cx));
        }
        cx.notify();
    }

    /// Returns the currently visible runtime alert message (when an active [`RuntimeFault`] is
    /// present and has not been dismissed for this fault state).
    #[must_use]
    pub fn active_runtime_alert_message(&self, cx: &App) -> Option<String> {
        let store = self.store.read(cx);
        let fault = store
            .runtime()
            .active_fault(store.settings().local.service_mode_enabled)?;
        if self.dismissed_alert_fault.as_ref() == Some(&fault) {
            return None;
        }
        Some(crate::i18n::localize_runtime_fault(&fault))
    }

    /// Dismisses the currently displayed runtime alert banner until a new fault state arrives.
    pub fn dismiss_runtime_alert(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.dismissed_alert_fault = store
            .runtime()
            .active_fault(store.settings().local.service_mode_enabled);
        cx.notify();
    }

    /// Triggers kernel start, stop, or restart from the top-bar split button with an in-flight
    /// guard and visible loading spinner.
    pub fn trigger_topbar_kernel_action(
        &mut self,
        action: TopbarKernelAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel_action_busy || self.alert_action_busy {
            return false;
        }
        self.kernel_action_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res: Result<(), verve_core::CoreError> = match action {
                    TopbarKernelAction::Start => commands.request_start_kernel().await.map(|_| ()),
                    TopbarKernelAction::Stop => commands.request_stop_kernel().await,
                    TopbarKernelAction::Restart => {
                        commands.request_restart_kernel().await.map(|_| ())
                    }
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel_action_busy = false;
                        match res {
                            Ok(()) => {
                                let toast_key = match action {
                                    TopbarKernelAction::Start => {
                                        "settings.kernel.kernel_started_toast"
                                    }
                                    TopbarKernelAction::Stop => {
                                        "settings.kernel.kernel_stopped_toast"
                                    }
                                    TopbarKernelAction::Restart => {
                                        "shell.runtime_alert.restarted_toast"
                                    }
                                };
                                this.commands
                                    .notify_info(rust_i18n::t!(toast_key).into_owned());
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

    /// Triggers an on-demand egress IP lookup from the top-bar kernel menu.
    ///
    /// Shares the in-memory `RuntimeSlice::exit_ip` state with Overview; when triggered from a
    /// non-Overview route, surfaces the result or error in a toast.
    pub fn trigger_topbar_exit_ip_lookup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.store.read(cx).runtime().exit_ip_loading {
            return false;
        }
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.lookup_exit_ip().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let on_overview = this.active_route == RouteId::Overview;
                        if !on_overview {
                            match res {
                                Ok(info) => {
                                    let route =
                                        crate::features::overview::format_exit_ip_route_label(
                                            &info,
                                        );
                                    let summary =
                                        crate::features::overview::format_exit_ip_summary(&info);
                                    this.commands.notify_info(format!("{summary} · {route}"));
                                }
                                Err(err) => {
                                    this.commands.notify_core_error(&err);
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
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

    /// Switches from Service Mode back to Direct Mode (and starts the kernel if an active profile
    /// is configured) from the runtime alert banner, used by portable installs on hosts without
    /// `verve-service`.
    pub fn trigger_alert_switch_to_direct_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.alert_action_busy {
            return false;
        }
        self.alert_action_busy = true;
        cx.notify();

        let should_start_after = {
            let runtime = self.store.read(cx).runtime();
            !runtime.kernel_running && runtime.active_profile_id.is_some()
        };
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let mut res = commands.request_set_service_mode(false).await;
                if res.is_ok() && should_start_after {
                    res = commands.request_start_kernel().await.map(|_| ());
                }
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.alert_action_busy = false;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("shell.runtime_alert.switched_to_direct_toast")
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

    fn toggle_tun_from_shell(&mut self, enable: bool, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_tun_enabled(enable).await;
                let _ = cx.update(|window, cx| {
                    if let Err(err) = res {
                        if enable
                            && let CoreError::TunUnavailable(
                                reason @ (TunUnavailableReason::ServiceNotInstalled
                                | TunUnavailableReason::ServiceNeedsRepair),
                            ) = err
                        {
                            let _ = weak.update(cx, |shell, cx| {
                                shell.open_tun_service_confirm_from_shell(reason, window, cx);
                            });
                        } else {
                            commands.notify_core_error(&err);
                        }
                    }
                });
            })
            .detach();
    }

    fn open_tun_service_confirm_from_shell(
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
        let commands = self.commands.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!(title_key).into_owned(),
            rust_i18n::t!(desc_key).into_owned(),
            rust_i18n::t!(confirm_key).into_owned(),
            move |window, cx| {
                let commands = commands.clone();
                window
                    .spawn(cx, async move |_| {
                        match commands
                            .request_service_action(ServiceControlAction::InstallAndEnableTun)
                            .await
                        {
                            Ok(_) => {
                                commands.notify_info(
                                    rust_i18n::t!("overview.tun.service_tun_enabled_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                commands.notify_core_error(&err);
                            }
                        }
                    })
                    .detach();
            },
        );
        self.shell_handle.open_confirm(spec, window, cx);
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

    /// Returns the shell's [`CommandPaletteState`] entity.
    pub fn command_palette(&self) -> &Entity<CommandPaletteState> {
        &self.command_palette
    }

    /// Opens the shell command palette and focuses its search input.
    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette
            .update(cx, |palette, cx| palette.open(window, cx));
    }

    /// Toggles the shell command palette open or closed (`Ctrl+K` / `Cmd+K`).
    pub fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette
            .update(cx, |palette, cx| palette.toggle(window, cx));
    }

    /// Returns the scoped [`SnackbarHost`] entity.
    pub fn snackbar_host(&self) -> &Entity<SnackbarHost> {
        &self.snackbar_host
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

    fn render_top_nav_pills(
        &self,
        compact: bool,
        tokens: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reduced = cx.reduce_motion();
        let active_idx = route_index(self.active_route);
        {
            let mut metrics = self.nav_metrics.borrow_mut();
            metrics.sync_layout_key(crate::i18n::current_locale(), compact);
        }
        let measured_active = self.nav_metrics.borrow().active_rect(active_idx);

        let track_metrics = Rc::clone(&self.nav_metrics);
        let track_measure_canvas = canvas(
            move |bounds, _, _| {
                let x = f32::from(bounds.origin.x);
                track_metrics.borrow_mut().track_origin_x = Some(x);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let sliding_pill = measured_active.map(|(target_x, target_w)| {
            let (anim_x, anim_w) = if reduced {
                (target_x.max(0.0), target_w.max(24.0))
            } else {
                let theme = current_material_theme(window, cx);
                let pill_motion =
                    theme
                        .motion
                        .spec(MotionKind::Spatial, MotionSpeed::Default, false);
                (
                    animate("verve-nav-pill-x", target_x, pill_motion, window, cx).max(0.0),
                    animate("verve-nav-pill-w", target_w, pill_motion, window, cx).max(24.0),
                )
            };
            let pill = div()
                .id("verve-nav-active-pill")
                .absolute()
                .top(px(3.0))
                .bottom(px(3.0))
                .left(px(anim_x))
                .w(px(anim_w))
                .rounded_full()
                .bg(tokens.primary_container);
            #[cfg(any(test, feature = "test-support"))]
            let pill = pill.test_support();
            pill
        });

        let mut track = div()
            .id("verve-primary-nav")
            .role(Role::TabList)
            .aria_label(rust_i18n::t!("shell.primary_nav").into_owned())
            .relative()
            .overflow_hidden()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .p(px(3.0))
            .rounded_full()
            .bg(tokens.surface_container_high)
            .child(track_measure_canvas)
            .children(sliding_pill);

        for (idx, desc) in route_registry().iter().enumerate() {
            let route = desc.route;
            let active = route == self.active_route;
            let label: SharedString = route.localized_label().into();
            let weak_click = cx.weak_entity();
            let weak_a11y = cx.weak_entity();
            let weak_key = cx.weak_entity();
            let tab_focus = self.nav_tab_focus[idx].clone();
            let prev_focus = self.nav_tab_focus[(idx + 4) % 5].clone();
            let next_focus = self.nav_tab_focus[(idx + 1) % 5].clone();
            let first_focus = self.nav_tab_focus[0].clone();
            let last_focus = self.nav_tab_focus[4].clone();
            let a11y_focus = tab_focus.clone();
            let icon = route.icon_for_state(active).size(px(16.0));

            let fg = if active {
                tokens.on_primary_container
            } else {
                tokens.on_surface_variant
            };
            // Fallback fill only on frame 0 before initial canvas measurement settles.
            let resting_bg = if active && measured_active.is_none() {
                tokens.primary_container
            } else {
                gpui::transparent_black()
            };
            let hover_bg = if active {
                resting_bg
            } else {
                tokens.surface_container_highest.opacity(0.65)
            };
            let hover_fg = if active {
                tokens.on_primary_container
            } else {
                tokens.on_surface
            };

            let item_metrics = Rc::clone(&self.nav_metrics);
            let item_measure = canvas(
                move |bounds, window, _| {
                    let next = (f32::from(bounds.origin.x), f32::from(bounds.size.width));
                    let mut m = item_metrics.borrow_mut();
                    m.tab_bounds[idx] = Some(next);
                    if idx == active_idx {
                        let current_rect = m.active_rect(active_idx);
                        let rect_changed = match (m.last_active_rect, current_rect) {
                            (Some((px_x, px_w)), Some((nx_x, nx_w))) => {
                                (px_x - nx_x).abs() > 0.5 || (px_w - nx_w).abs() > 0.5
                            }
                            (None, Some(_)) => true,
                            _ => false,
                        };
                        if rect_changed {
                            m.last_active_rect = current_rect;
                            if window.is_visible() {
                                window.request_animation_frame();
                            }
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();

            let item = div()
                .id(SharedString::from(format!("verve-nav-{}", desc.id)))
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .track_focus(&tab_focus)
                .relative()
                .h(px(34.0))
                .px(if compact { px(10.0) } else { px(8.0) })
                .rounded_full()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .cursor_pointer()
                .bg(resting_bg)
                .text_color(fg)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(|a| a.rounded(px(12.0)))
                .on_click(move |_, window, cx| {
                    let _ = weak_click.update(cx, |shell, cx| {
                        shell.navigate(route, window, cx);
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    a11y_focus.focus(window, cx);
                    let _ = weak_a11y.update(cx, |shell, cx| {
                        shell.navigate(route, window, cx);
                    });
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.modifiers.modified() {
                        return;
                    }
                    let target = match ev.keystroke.key.as_str() {
                        "enter" | "space" => Some((route, None)),
                        "left" => Some((route_for_index((idx + 4) % 5), Some(&prev_focus))),
                        "right" => Some((route_for_index((idx + 1) % 5), Some(&next_focus))),
                        "home" => Some((route_for_index(0), Some(&first_focus))),
                        "end" => Some((route_for_index(4), Some(&last_focus))),
                        _ => None,
                    };
                    if let Some((next_route, next_focus_handle)) = target {
                        if let Some(handle) = next_focus_handle {
                            handle.focus(window, cx);
                        }
                        let _ = weak_key.update(cx, |shell, cx| {
                            shell.navigate(next_route, window, cx);
                        });
                        cx.stop_propagation();
                    }
                })
                .child(item_measure)
                .child(icon)
                .when(!compact, |btn| {
                    btn.child(
                        Text::label_medium(label.clone())
                            .emphasized(active)
                            .color_override(fg),
                    )
                });

            #[cfg(any(test, feature = "test-support"))]
            let item = item.test_support();

            let nav_item = if compact {
                Tooltip::plain(
                    SharedString::from(format!("verve-nav-{}-tooltip", desc.id)),
                    item,
                    label,
                )
                .into_any_element()
            } else {
                item.into_any_element()
            };

            track = track.child(nav_item);
        }

        #[cfg(any(test, feature = "test-support"))]
        return track.test_support().into_any_element();

        #[cfg(not(any(test, feature = "test-support")))]
        track.into_any_element()
    }

    fn render_kernel_split_button(
        &self,
        runtime: &RuntimeSlice,
        compact: bool,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let service_mode_enabled = self.store.read(cx).settings().local.service_mode_enabled;
        let (resolved_health_state, resolved_health_label) =
            resolve_health_indicator_for_mode(runtime, service_mode_enabled);
        let is_busy = self.kernel_action_busy
            || self.alert_action_busy
            || runtime.kernel_transition.is_busy()
            || runtime.service_busy.is_some();
        let health_state = if is_busy {
            KernelHealthState::Starting
        } else {
            resolved_health_state
        };
        let health_label = resolved_health_label;
        // Calm Concept C split button: secondary_container background + small crisp status dot
        // (primary green when running, outline when stopped, warning when starting, small error
        // dot ONLY on fault — never a loud red top-bar alarm pill).
        let dot_color = match health_state {
            KernelHealthState::Running => tokens.primary,
            KernelHealthState::Starting => tokens.warning,
            KernelHealthState::Stopped => tokens.outline,
            KernelHealthState::Fault => tokens.error,
        };
        let running = runtime.kernel_running;
        let mixed_port = runtime.mixed_port;

        let weak_primary = cx.weak_entity();
        let weak_toggle = cx.weak_entity();
        let weak_restart = cx.weak_entity();
        let weak_exit_ip = cx.weak_entity();
        let store_copy = self.store.clone();
        let cmds_copy = self.commands.clone();
        let cmds_theme = self.commands.clone();
        let next_theme_mode = if tokens.is_dark { "light" } else { "dark" };
        let theme_label = if tokens.is_dark {
            rust_i18n::t!("settings.theme.light").into_owned()
        } else {
            rust_i18n::t!("settings.theme.dark").into_owned()
        };
        let theme_icon_symbol = if tokens.is_dark {
            Symbol::LIGHT_MODE
        } else {
            Symbol::DARK_MODE
        };

        let toggle_label = if running {
            rust_i18n::t!("overview.stop_kernel").into_owned()
        } else {
            rust_i18n::t!("overview.start_kernel").into_owned()
        };
        let toggle_symbol = if running {
            Symbol::STOP_CIRCLE
        } else {
            Symbol::PLAY_ARROW
        };

        let menu_items = vec![
            MenuItem::new("kernel-menu-toggle", toggle_label)
                .leading(move || symbol_icon(toggle_symbol).size(px(18.0)))
                .on_activate(move |window, cx| {
                    let action = if running {
                        TopbarKernelAction::Stop
                    } else {
                        TopbarKernelAction::Start
                    };
                    let _ = weak_toggle.update(cx, |shell, cx| {
                        shell.trigger_topbar_kernel_action(action, window, cx);
                    });
                }),
            MenuItem::new(
                "kernel-menu-restart",
                rust_i18n::t!("overview.restart_kernel").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::RESTART_ALT).size(px(18.0)))
            .on_activate(move |window, cx| {
                let _ = weak_restart.update(cx, |shell, cx| {
                    shell.trigger_topbar_kernel_action(TopbarKernelAction::Restart, window, cx);
                });
            }),
            MenuItem::new(
                "kernel-menu-exit-ip",
                rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::MY_LOCATION).size(px(18.0)))
            .on_activate(move |window, cx| {
                let _ = weak_exit_ip.update(cx, |shell, cx| {
                    shell.trigger_topbar_exit_ip_lookup(window, cx);
                });
            }),
            MenuItem::new(
                "kernel-menu-copy-proxy",
                rust_i18n::t!("tray.copy_terminal_proxy").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::TERMINAL).size(px(18.0)))
            .on_activate(move |_, cx| {
                let shell = TerminalShell::resolve_preferred(
                    store_copy
                        .read(cx)
                        .settings()
                        .local
                        .terminal_shell
                        .as_deref(),
                );
                let cmd = format_terminal_proxy_command(shell, LOOPBACK_PROXY_HOST, mixed_port);
                cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                cmds_copy.notify_info(
                    rust_i18n::t!("overview.terminal_proxy.copied", shell = shell.label())
                        .into_owned(),
                );
            }),
            MenuItem::new("kernel-menu-theme", theme_label)
                .leading(move || symbol_icon(theme_icon_symbol).size(px(18.0)))
                .on_activate(move |_, _| {
                    cmds_theme.set_theme_mode(next_theme_mode);
                }),
        ];

        let is_starting = matches!(health_state, KernelHealthState::Starting);
        let status_indicator = if is_starting {
            MorphLoader::new("verve-kernel-starting-loader", health_label.clone())
                .size(px(12.0))
                .color(dot_color)
                .into_any_element()
        } else {
            div()
                .size(px(8.0))
                .rounded_full()
                .flex_none()
                .bg(dot_color)
                .into_any_element()
        };

        let leading_content = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .when(compact, |row| row.min_w(px(20.0)))
            .gap(px(6.0))
            .child(status_indicator)
            .when(!compact, |row| {
                row.child(
                    Text::label_medium(health_label.clone())
                        .emphasized(true)
                        .color_override(tokens.on_secondary_container),
                )
            });

        let action_hint = if is_starting {
            None
        } else if running {
            Some(rust_i18n::t!("shell.health.click_to_restart").into_owned())
        } else {
            Some(rust_i18n::t!("shell.health.click_to_start").into_owned())
        };
        let split_tooltip = match (
            resolve_health_tooltip_for_mode(runtime, service_mode_enabled),
            action_hint,
        ) {
            (Some(detail), Some(hint)) => Some(format!("{detail}\n{hint}")),
            (Some(detail), None) => Some(detail),
            (None, Some(hint)) => Some(hint),
            (None, None) => None,
        };

        let split = EditorialSplitButton::new(
            "verve-kernel-split-btn",
            health_label,
            rust_i18n::t!("shell.kernel_more_actions").into_owned(),
            menu_items,
        )
        .leading_content(leading_content)
        .disabled(is_starting)
        .when_some(split_tooltip, |btn, tip| btn.tooltip(tip))
        .on_activate(move |window, cx| {
            if is_starting {
                return;
            }
            let action = if running {
                TopbarKernelAction::Restart
            } else {
                TopbarKernelAction::Start
            };
            let _ = weak_primary.update(cx, |shell, cx| {
                shell.trigger_topbar_kernel_action(action, window, cx);
            });
        });

        split.into_any_element()
    }

    fn render_top_nav_bar(
        &self,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let platform = ChromePlatform::current();
        let fullscreen = window.is_fullscreen();
        let show_traffic_light_inset = platform.uses_traffic_lights() && !fullscreen;
        let viewport_width = f32::from(window.viewport_size().width);

        let compact_nav = self.compact_nav || viewport_width < COMPACT_NAV_BREAKPOINT_PX;
        let compact_brand = self.compact_nav || viewport_width < COMPACT_BRAND_BREAKPOINT_PX;
        let compact_split = viewport_width < COMPACT_SPLIT_BREAKPOINT_PX;

        // `TitleBar::leading` adds 8px leading padding when no macOS traffic-light inset is shown,
        // so 10px here preserves the 18px editorial brand margin on Windows/Linux.
        let brand_slot = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .pl(if show_traffic_light_inset {
                px(8.0)
            } else {
                px(10.0)
            })
            .child(VerveLogoMark::new().id("verve-brand-emblem").size(px(32.0)))
            .when(!compact_brand, |slot| {
                slot.child(
                    Text::title_medium("Verve")
                        .emphasized(true)
                        .color_override(tokens.on_surface),
                )
            });

        let nav_pills = self.render_top_nav_pills(compact_nav, tokens, window, cx);
        let split_slot = div()
            .pl(px(12.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(self.render_kernel_split_button(runtime, compact_split, tokens, cx));

        TitleBar::new("verve-top-nav")
            .show_title(false)
            .height(px(TITLE_BAR_HEIGHT_PX))
            .colors(TitleBarColors {
                background: Some(tokens.surface),
                active_foreground: Some(tokens.on_surface),
                inactive_foreground: Some(tokens.on_surface),
                border: None,
            })
            .caption_labels(CaptionButtonLabels {
                minimize: rust_i18n::t!("shell.window.minimize").into_owned().into(),
                maximize: rust_i18n::t!("shell.window.maximize").into_owned().into(),
                restore: rust_i18n::t!("shell.window.restore").into_owned().into(),
                close: rust_i18n::t!("shell.window.close").into_owned().into(),
            })
            .leading(brand_slot)
            .center(nav_pills)
            .trailing(split_slot)
            .into_any_element()
    }

    fn render_runtime_alert_banner(
        &self,
        window: &Window,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let service_mode_enabled = self.store.read(cx).settings().local.service_mode_enabled;
        let fault = runtime.active_fault(service_mode_enabled)?;
        if self.dismissed_alert_fault.as_ref() == Some(&fault) {
            return None;
        }
        let message = crate::i18n::localize_runtime_fault(&fault);
        let title = crate::i18n::localize_runtime_fault_title(&fault);
        let is_service_fault = matches!(
            fault.code,
            RuntimeFaultCode::ServiceNeedsRepair { .. }
                | RuntimeFaultCode::ServiceUnavailable { .. }
        );
        let icon = if is_service_fault {
            symbol_icon(Symbol::BUILD)
        } else {
            symbol_icon(Symbol::ERROR)
        };
        let action_busy = self.alert_action_busy
            || runtime.kernel_transition.is_busy()
            || runtime.service_busy.is_some();

        let primary_action = fault.primary_action.unwrap_or(if is_service_fault {
            RecoveryAction::RepairService
        } else {
            RecoveryAction::RestartKernel
        });
        let primary_btn = self.build_recovery_action_button(primary_action, true, action_busy, cx);
        let secondary_btn = fault
            .secondary_action
            .map(|action| self.build_recovery_action_button(action, false, action_busy, cx));

        let dismiss_weak = cx.weak_entity();
        let banner = Banner::new("shell-runtime-alert-banner", message)
            .title(title)
            .tone(SemanticTone::Danger)
            .shape(CornerShape::Radii([20.0; 4]))
            .colors(BannerColors {
                container: Some(tokens.error_container),
                title: Some(tokens.on_error_container),
                message: Some(tokens.on_error_container),
                icon: Some(tokens.error),
                border: Some(gpui::transparent_black()),
                dismiss: Some(tokens.on_error_container),
            })
            .icon(icon)
            .actions_content(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(primary_btn)
                    .children(secondary_btn),
            )
            .dismiss_label(rust_i18n::t!("shell.runtime_alert.dismiss").into_owned())
            .on_dismiss(move |_, cx| {
                let _ = dismiss_weak.update(cx, |shell, cx| {
                    shell.dismiss_runtime_alert(cx);
                });
            });

        let layout = verve_ui_kit::PageLayout::current(window, cx);
        let layout = match self.active_route() {
            RouteId::Proxies | RouteId::Activity => layout.wide(),
            _ => layout,
        };
        Some(
            layout
                .column()
                .flex_none()
                .pt(px(8.0))
                .child(banner)
                .into_any_element(),
        )
    }

    fn build_recovery_action_button(
        &self,
        action: RecoveryAction,
        primary: bool,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let label = crate::i18n::localize_recovery_action(action);
        let id = match action {
            RecoveryAction::RepairService => "shell-alert-repair-service",
            RecoveryAction::SwitchToDirectMode => "shell-alert-switch-direct",
            RecoveryAction::RestartKernel => "shell-alert-restart-kernel",
            RecoveryAction::StartKernel => "shell-alert-start-kernel",
            RecoveryAction::OpenServiceSettings
            | RecoveryAction::OpenKernelSettings
            | RecoveryAction::OpenNetworkSettings => "shell-alert-open-settings",
            RecoveryAction::OpenProfiles => "shell-alert-open-profiles",
        };
        let mut btn = if primary {
            Button::filled(id, label)
        } else {
            Button::text(id, label)
        }
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger);

        match action {
            RecoveryAction::RepairService => {
                btn = btn.leading_icon(symbol_icon(Symbol::BUILD)).loading(busy);
            }
            RecoveryAction::SwitchToDirectMode => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::SWAP_HORIZ))
                    .loading(busy);
            }
            RecoveryAction::RestartKernel => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::RESTART_ALT))
                    .loading(busy);
            }
            RecoveryAction::StartKernel => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                    .loading(busy);
            }
            RecoveryAction::OpenServiceSettings
            | RecoveryAction::OpenKernelSettings
            | RecoveryAction::OpenNetworkSettings
            | RecoveryAction::OpenProfiles => {
                btn = btn.disabled(busy);
            }
        }

        let weak = cx.weak_entity();
        btn.on_activate(move |window, cx| {
            let _ = weak.update(cx, |shell, cx| match action {
                RecoveryAction::RepairService => {
                    shell.trigger_alert_repair_service(window, cx);
                }
                RecoveryAction::SwitchToDirectMode => {
                    shell.trigger_alert_switch_to_direct_mode(window, cx);
                }
                RecoveryAction::RestartKernel => {
                    shell.trigger_alert_restart_kernel(window, cx);
                }
                RecoveryAction::StartKernel => {
                    shell.trigger_topbar_kernel_action(TopbarKernelAction::Start, window, cx);
                }
                RecoveryAction::OpenServiceSettings | RecoveryAction::OpenNetworkSettings => {
                    shell.navigate_to_settings_category(SettingsCategory::Network, window, cx);
                }
                RecoveryAction::OpenKernelSettings => {
                    shell.navigate_to_settings_category(SettingsCategory::Kernel, window, cx);
                }
                RecoveryAction::OpenProfiles => {
                    shell.navigate(RouteId::Profiles, window, cx);
                }
            });
        })
    }

    fn render_command_palette(
        &self,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mod_prefix = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };

        let nav_group = CommandGroup::new(
            rust_i18n::t!("command_palette.groups.navigation").into_owned(),
            [
                CommandItem::new(
                    "nav:overview",
                    rust_i18n::t!("command_palette.items.go_overview").into_owned(),
                )
                .icon(IconName::ArrowForward)
                .shortcut(format!("{mod_prefix}1"))
                .keywords(["overview", "home", "dashboard", "概览"]),
                CommandItem::new(
                    "nav:proxies",
                    rust_i18n::t!("command_palette.items.go_proxies").into_owned(),
                )
                .icon(IconName::ArrowForward)
                .shortcut(format!("{mod_prefix}2"))
                .keywords(["proxies", "nodes", "latency", "代理", "节点"]),
                CommandItem::new(
                    "nav:profiles",
                    rust_i18n::t!("command_palette.items.go_profiles").into_owned(),
                )
                .icon(IconName::Description)
                .shortcut(format!("{mod_prefix}3"))
                .keywords(["profiles", "subscriptions", "yaml", "配置", "订阅"]),
                CommandItem::new(
                    "nav:activity",
                    rust_i18n::t!("command_palette.items.go_activity").into_owned(),
                )
                .icon(IconName::ArrowForward)
                .shortcut(format!("{mod_prefix}4"))
                .keywords([
                    "activity",
                    "connections",
                    "rules",
                    "logs",
                    "活动",
                    "连接",
                    "规则",
                    "日志",
                ]),
                CommandItem::new(
                    "nav:settings",
                    rust_i18n::t!("command_palette.items.go_settings").into_owned(),
                )
                .icon(IconName::ArrowForward)
                .shortcut(format!("{mod_prefix}5"))
                .keywords(["settings", "preferences", "dns", "tun", "设置"]),
            ],
        );

        let sysproxy_enabled = runtime.system_proxy_enabled;
        let tun_enabled = runtime.tun_enabled;
        let mixed_port = runtime.mixed_port;
        let kernel_running = runtime.kernel_running;
        let store_palette = self.store.clone();
        let mode_icon = |mode: ProxyMode| {
            if runtime.proxy_mode == mode {
                IconName::Check
            } else {
                IconName::ChevronRight
            }
        };

        let sysproxy_label = if sysproxy_enabled {
            rust_i18n::t!("command_palette.items.disable_system_proxy").into_owned()
        } else {
            rust_i18n::t!("command_palette.items.enable_system_proxy").into_owned()
        };
        let tun_label = if tun_enabled {
            rust_i18n::t!("command_palette.items.disable_tun").into_owned()
        } else {
            rust_i18n::t!("command_palette.items.enable_tun").into_owned()
        };

        let routing_group = CommandGroup::new(
            rust_i18n::t!("command_palette.groups.routing").into_owned(),
            [
                CommandItem::new(
                    "mode:rule",
                    rust_i18n::t!("command_palette.items.mode_rule").into_owned(),
                )
                .icon(mode_icon(ProxyMode::Rule))
                .keywords(["rule", "mode", "routing", "规则"]),
                CommandItem::new(
                    "mode:global",
                    rust_i18n::t!("command_palette.items.mode_global").into_owned(),
                )
                .icon(mode_icon(ProxyMode::Global))
                .keywords(["global", "mode", "routing", "全局"]),
                CommandItem::new(
                    "mode:direct",
                    rust_i18n::t!("command_palette.items.mode_direct").into_owned(),
                )
                .icon(mode_icon(ProxyMode::Direct))
                .keywords(["direct", "mode", "routing", "直连"]),
                CommandItem::new("network:toggle-sysproxy", sysproxy_label)
                    .icon(if sysproxy_enabled {
                        IconName::Check
                    } else {
                        IconName::MotionPhotosOn
                    })
                    .keywords(["system proxy", "sysproxy", "proxy", "系统代理"]),
                CommandItem::new("network:toggle-tun", tun_label)
                    .icon(if tun_enabled {
                        IconName::Check
                    } else {
                        IconName::Contrast
                    })
                    .keywords(["tun", "vpn", "virtual nic", "虚拟网卡"]),
                CommandItem::new(
                    "network:copy-terminal-proxy",
                    rust_i18n::t!("command_palette.items.copy_terminal_proxy").into_owned(),
                )
                .icon(IconName::Edit)
                .keywords([
                    "terminal",
                    "shell",
                    "export",
                    "env",
                    "http_proxy",
                    "终端",
                    "代理命令",
                ]),
            ],
        );

        let kernel_toggle_label = if kernel_running {
            rust_i18n::t!("command_palette.items.stop_kernel").into_owned()
        } else {
            rust_i18n::t!("command_palette.items.start_kernel").into_owned()
        };
        let next_theme_mode = if tokens.is_dark { "light" } else { "dark" };
        let theme_label = if tokens.is_dark {
            rust_i18n::t!("command_palette.items.toggle_theme_light").into_owned()
        } else {
            rust_i18n::t!("command_palette.items.toggle_theme_dark").into_owned()
        };
        let theme_icon = if tokens.is_dark {
            IconName::LightMode
        } else {
            IconName::DarkMode
        };

        let actions_group = CommandGroup::new(
            rust_i18n::t!("command_palette.groups.actions").into_owned(),
            [
                CommandItem::new("kernel:toggle", kernel_toggle_label)
                    .icon(if kernel_running {
                        IconName::Close
                    } else {
                        IconName::MotionPhotosOn
                    })
                    .keywords(["kernel", "mihomo", "start", "stop", "内核", "启动", "停止"]),
                CommandItem::new(
                    "kernel:restart",
                    rust_i18n::t!("command_palette.items.restart_kernel").into_owned(),
                )
                .icon(IconName::MotionPhotosOn)
                .keywords(["kernel", "mihomo", "restart", "reload", "内核", "重启"]),
                CommandItem::new("theme:toggle", theme_label)
                    .icon(theme_icon)
                    .keywords([
                        "theme",
                        "dark",
                        "light",
                        "appearance",
                        "主题",
                        "深色",
                        "浅色",
                    ]),
                CommandItem::new(
                    "profiles:import-url",
                    rust_i18n::t!("overview.profile_card.import_subscription").into_owned(),
                )
                .icon(IconName::Edit)
                .keywords(["import subscription", "url", "导入订阅"]),
                CommandItem::new(
                    "profiles:import-local",
                    rust_i18n::t!("profiles.new_local_btn").into_owned(),
                )
                .icon(IconName::Archive)
                .keywords([
                    "import local",
                    "New / Import Local",
                    "新建 / 导入本地",
                    "yaml",
                    "本地配置",
                    "导入文件",
                ]),
                CommandItem::new(
                    "profiles:refresh-all",
                    rust_i18n::t!("command_palette.items.refresh_all_profiles").into_owned(),
                )
                .icon(IconName::Archive)
                .keywords([
                    "profiles",
                    "subscriptions",
                    "refresh",
                    "update",
                    "订阅",
                    "更新",
                    "刷新",
                ]),
            ],
        );

        let weak_shell = cx.weak_entity();
        let commands = self.commands.clone();
        let scrim_opacity = if tokens.is_dark { 0.52 } else { 0.28 };

        let mut groups = vec![nav_group, routing_group, actions_group];
        if self.command_palette.read(cx).is_open(cx) {
            let index = if self.active_route == RouteId::Settings {
                0
            } else {
                groups.len()
            };
            groups.insert(index, SettingsField::commands());
        }

        CommandPalette::grouped("verve-command-palette", &self.command_palette, groups)
            .accessible_label(rust_i18n::t!("command_palette.accessible_label").into_owned())
            .placeholder(rust_i18n::t!("command_palette.placeholder").into_owned())
            .empty_label(rust_i18n::t!("command_palette.empty").into_owned())
            .clear_label(rust_i18n::t!("material.clear").into_owned())
            .close_label(rust_i18n::t!("shell.window.close").into_owned())
            .scrim_top_inset(px(TITLE_BAR_HEIGHT_PX))
            .layer(1)
            .scrim_opacity(scrim_opacity)
            .on_select(move |item, window, cx| match item.id().as_ref() {
                id if id.starts_with("settings:") => {
                    if let Some(field) = SettingsField::from_command(id) {
                        let _ = weak_shell.update(cx, |shell, cx| {
                            shell.navigate_settings(SettingsTarget::Field(field), window, cx)
                        });
                    }
                }
                "nav:overview" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.navigate(RouteId::Overview, window, cx);
                    });
                }
                "nav:proxies" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.navigate(RouteId::Proxies, window, cx);
                    });
                }
                "nav:profiles" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.navigate(RouteId::Profiles, window, cx);
                    });
                }
                "nav:activity" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.navigate(RouteId::Activity, window, cx);
                    });
                }
                "nav:settings" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.navigate(RouteId::Settings, window, cx);
                    });
                }
                "mode:rule" => commands.set_proxy_mode(ProxyMode::Rule),
                "mode:global" => commands.set_proxy_mode(ProxyMode::Global),
                "mode:direct" => commands.set_proxy_mode(ProxyMode::Direct),
                "network:toggle-sysproxy" => commands.set_system_proxy(!sysproxy_enabled),
                "network:toggle-tun" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.toggle_tun_from_shell(!tun_enabled, window, cx);
                    });
                }
                "network:copy-terminal-proxy" => {
                    let shell = TerminalShell::resolve_preferred(
                        store_palette
                            .read(cx)
                            .settings()
                            .local
                            .terminal_shell
                            .as_deref(),
                    );
                    let cmd = format_terminal_proxy_command(shell, LOOPBACK_PROXY_HOST, mixed_port);
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                    commands.notify_info(
                        rust_i18n::t!("overview.terminal_proxy.copied", shell = shell.label())
                            .into_owned(),
                    );
                }
                "kernel:toggle" => {
                    if kernel_running {
                        commands.stop_kernel();
                    } else {
                        commands.start_kernel();
                    }
                }
                "kernel:restart" => commands.restart_kernel(),
                "theme:toggle" => commands.set_theme_mode(next_theme_mode),
                id @ ("profiles:import-url" | "profiles:import-local") => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.open_profile_import(id == "profiles:import-local", window, cx);
                    });
                }
                "profiles:refresh-all" => commands.refresh_all_profiles(),
                _ => {}
            })
            .into_any_element()
    }
}

#[cfg(test)]
fn dispatch_toast_snackbar(
    host: &mut SnackbarHost,
    toast: ToastNotification,
    active_error_id: &mut Option<SnackbarId>,
    window: &mut Window,
    cx: &mut Context<SnackbarHost>,
) {
    dispatch_toast_snackbar_with_commands(host, toast, None, active_error_id, window, cx);
}

fn dispatch_toast_snackbar_with_commands(
    host: &mut SnackbarHost,
    toast: ToastNotification,
    commands: Option<(&CommandDispatcher, &WeakEntity<AppShell>)>,
    active_error_id: &mut Option<SnackbarId>,
    window: &mut Window,
    cx: &mut Context<SnackbarHost>,
) {
    let has_action = toast.action.is_some();
    let mut snackbar = if toast.is_error {
        Snackbar::new(toast.message)
            .tone(SemanticTone::Danger)
            .timeout(Some(ERROR_SNACKBAR_TIMEOUT))
    } else {
        Snackbar::new(toast.message)
            .tone(SemanticTone::Default)
            .timeout(Some(if has_action {
                ERROR_SNACKBAR_TIMEOUT
            } else {
                INFO_SNACKBAR_TIMEOUT
            }))
    };

    if let (Some(action), Some((cmds, shell))) = (toast.action, commands) {
        let cmds = cmds.clone();
        match action {
            ToastAction::OpenOverview => {
                let shell = shell.clone();
                snackbar = snackbar.action(
                    rust_i18n::t!("command_palette.items.go_overview").into_owned(),
                    move |window, cx| {
                        let _ = shell
                            .update(cx, |this, cx| this.navigate(RouteId::Overview, window, cx));
                    },
                );
            }
            ToastAction::ActivateProfile(profile_id) => {
                snackbar = snackbar.action(
                    rust_i18n::t!("profiles.activate_btn").into_owned(),
                    move |_, _| {
                        cmds.activate_profile(profile_id.clone());
                    },
                );
            }
            ToastAction::RefreshProfile(profile_id) => {
                snackbar = snackbar.action(
                    rust_i18n::t!("profiles.toast_update_btn").into_owned(),
                    move |_, _| {
                        cmds.refresh_profile(profile_id.clone());
                    },
                );
            }
        }
    }

    if toast.is_error {
        host.clear_queue(cx);
        let id = host.replace(snackbar, window, cx);
        *active_error_id = Some(id);
    } else if host
        .current()
        .is_some_and(|(id, _)| Some(id) == *active_error_id)
    {
        host.clear_queue(cx);
        host.enqueue(snackbar, window, cx);
    } else {
        *active_error_id = None;
        host.clear_queue(cx);
        host.replace(snackbar, window, cx);
    }
}

/// Kernel lifecycle action invoked from the top-bar split button or its dropdown menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopbarKernelAction {
    /// Start the supervised proxy kernel.
    Start,
    /// Stop the supervised proxy kernel.
    Stop,
    /// Restart the supervised proxy kernel cleanly.
    Restart,
}

/// Returns `true` when Service Mode is enabled but `verve-service` is currently unreachable or
/// timed out (so restarting the kernel alone cannot recover until the service is installed/started).
#[must_use]
pub fn service_unavailable_in_service_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> bool {
    runtime.is_service_unavailable_in_service_mode(service_mode_enabled)
}

/// Resolves the top-bar kernel health indicator state and label, including automatic crash
/// recovery, backend lifecycle transitions, and the first-start geo database download.
#[must_use]
pub fn resolve_health_indicator(runtime: &RuntimeSlice) -> (KernelHealthState, String) {
    resolve_health_indicator_for_mode(runtime, false)
}

/// Resolves the top-bar kernel health indicator state and label with full Service Mode awareness.
#[must_use]
pub fn resolve_health_indicator_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> (KernelHealthState, String) {
    if runtime.kernel_running {
        return (
            KernelHealthState::Running,
            rust_i18n::t!("shell.health.running").into_owned(),
        );
    }
    if runtime.kernel_transition.is_busy() {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!("shell.health.starting").into_owned(),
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
    if let Some(fault) = runtime.active_fault(service_mode_enabled) {
        return match fault.code {
            RuntimeFaultCode::ServiceNeedsRepair { .. }
            | RuntimeFaultCode::ServiceUnavailable { .. } => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.repair_needed").into_owned(),
            ),
            RuntimeFaultCode::GeoDataFailed => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.geo_failed").into_owned(),
            ),
            _ => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.fault").into_owned(),
            ),
        };
    }
    (
        KernelHealthState::Stopped,
        rust_i18n::t!("shell.health.stopped").into_owned(),
    )
}

/// Resolves the human-readable alert message for the highest-priority active [`RuntimeFault`].
#[must_use]
pub fn resolve_runtime_alert_message_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> Option<String> {
    runtime
        .active_fault(service_mode_enabled)
        .map(|fault| crate::i18n::localize_runtime_fault(&fault))
}

/// Resolves the human-readable alert message for [`RuntimeSlice::active_fault`] in Direct Mode.
#[must_use]
pub fn resolve_runtime_alert_message(runtime: &RuntimeSlice) -> Option<String> {
    resolve_runtime_alert_message_for_mode(runtime, false)
}

/// Resolves the tooltip text attached to the top-bar kernel status split button, including any
/// active runtime fault, previous-revision fallback notice, or kernel version.
#[must_use]
pub fn resolve_health_tooltip(runtime: &RuntimeSlice) -> Option<String> {
    resolve_health_tooltip_for_mode(runtime, false)
}

/// Resolves the tooltip text attached to the top-bar kernel status split button with Service Mode
/// awareness.
#[must_use]
pub fn resolve_health_tooltip_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> Option<String> {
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
    let primary =
        resolve_runtime_alert_message_for_mode(runtime, service_mode_enabled).or(geo_failure);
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
        content_outlet = content_outlet.child(
            SharedAxisTransition::new(
                ("verve-shell-route-axis", self.nav_transition_seq as usize),
                self.nav_transition_direction,
            )
            .fill_parent(true)
            .animate_on_mount(self.nav_transition_seq > 0)
            .child(ActiveRouteView::into_any_element(&self.active_view)),
        );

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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use verve_ui_kit::{build_material_theme, init_ui_kit};

    fn toast(message: &str, is_error: bool) -> ToastNotification {
        ToastNotification {
            message: message.to_owned(),
            is_error,
            action: None,
        }
    }

    #[gpui::test]
    fn dispatch_toast_snackbar_replaces_info_and_protects_active_error(cx: &mut TestAppContext) {
        assert_eq!(INFO_SNACKBAR_TIMEOUT, Duration::from_millis(2500));
        assert_eq!(ERROR_SNACKBAR_TIMEOUT, Duration::from_secs(5));

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        use gpui_material::test::TestAppContextExt as _;

        let (window, host) = cx.open_material_window(WindowOptions::default(), |_window, cx| {
            cx.new(|_| SnackbarHost::default())
        });

        let mut active_error_id: Option<SnackbarId> = None;

        cx.update_window(window, |_, window, cx| {
            host.update(cx, |host, cx| {
                // 1. Rapid info toasts immediately replace each other with pending_len() == 0.
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 1", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 2", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 3", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Saved 3")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());

                // 2. Error toast immediately replaces an active info toast and clears pending.
                dispatch_toast_snackbar(
                    host,
                    toast("Kernel error 1", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 1")
                );
                assert_eq!(host.pending_len(), 0);
                assert_eq!(host.current().map(|(id, _)| id), active_error_id);

                // 3. Multiple info toasts behind an active error keep the error visible and
                //    coalesce behind it to pending_len() == 1 (the latest info message).
                dispatch_toast_snackbar(
                    host,
                    toast("Queued info A", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Queued info B", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 1")
                );
                assert_eq!(host.pending_len(), 1);

                // A newer error toast replaces the active error and clears pending entries.
                dispatch_toast_snackbar(
                    host,
                    toast("Kernel error 2", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 2")
                );
                assert_eq!(host.pending_len(), 0);
                assert_eq!(host.current().map(|(id, _)| id), active_error_id);

                // Queue multiple info toasts behind Kernel error 2 so only the latest survives.
                dispatch_toast_snackbar(
                    host,
                    toast("Stale info", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Latest info", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 2")
                );
                assert_eq!(host.pending_len(), 1);

                // 4. Dismissing the active error promotes the coalesced latest info toast, and
                //    subsequent info toasts resume immediate replacement.
                host.dismiss(window, cx);
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Latest info")
                );
                assert_eq!(host.pending_len(), 0);

                dispatch_toast_snackbar(
                    host,
                    toast("Immediate replacement", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Immediate replacement")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());

                // 5. Dismissing an error toast with nothing queued clears active state cleanly so
                //    subsequent info toasts also resume immediate replacement.
                dispatch_toast_snackbar(
                    host,
                    toast("Transient error", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert!(active_error_id.is_some());
                host.dismiss(window, cx);
                assert!(host.current().is_none());

                dispatch_toast_snackbar(
                    host,
                    toast("Post-dismiss info 1", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Post-dismiss info 2", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Post-dismiss info 2")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());
            });
        })
        .unwrap();

        cx.update_window(window, |_, window, _| {
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[test]
    fn build_theme_from_settings_follows_system_and_respects_explicit_modes() {
        let mut settings = SettingsSlice::default();
        settings.syncable.theme_mode = "system".to_owned();
        settings.syncable.theme_seed_color = Some(0xFF9C_413D);
        settings.local.ui_density = "compact".to_owned();

        let light = build_theme_from_settings(&settings, WindowAppearance::Light);
        assert!(!verve_ui_kit::is_dark_theme(&light));
        assert_eq!(
            UiDensity::from_material_density(light.layout.density),
            UiDensity::Compact
        );

        let vibrant_light = build_theme_from_settings(&settings, WindowAppearance::VibrantLight);
        assert!(!verve_ui_kit::is_dark_theme(&vibrant_light));

        let dark = build_theme_from_settings(&settings, WindowAppearance::Dark);
        assert!(verve_ui_kit::is_dark_theme(&dark));
        assert_eq!(
            UiDensity::from_material_density(dark.layout.density),
            UiDensity::Compact
        );

        let vibrant_dark = build_theme_from_settings(&settings, WindowAppearance::VibrantDark);
        assert!(verve_ui_kit::is_dark_theme(&vibrant_dark));

        // Explicit modes ignore OS appearance changes.
        settings.syncable.theme_mode = "light".to_owned();
        assert!(!verve_ui_kit::is_dark_theme(&build_theme_from_settings(
            &settings,
            WindowAppearance::Dark
        )));

        settings.syncable.theme_mode = "dark".to_owned();
        assert!(verve_ui_kit::is_dark_theme(&build_theme_from_settings(
            &settings,
            WindowAppearance::Light
        )));

        let standard = build_theme_from_settings_with_contrast(
            &settings,
            WindowAppearance::Light,
            ContrastLevel::Standard,
        );
        let high = build_theme_from_settings_with_contrast(
            &settings,
            WindowAppearance::Light,
            ContrastLevel::High,
        );
        settings.local.high_contrast = true;
        let local = build_theme_from_settings(&settings, WindowAppearance::Light);
        let primary = gpui_material::theme::ColorRole::Primary;
        assert_eq!(high.colors.color(primary), local.colors.color(primary));
        assert_ne!(
            standard
                .colors
                .color(gpui_material::theme::ColorRole::Primary),
            high.colors.color(gpui_material::theme::ColorRole::Primary),
            "high contrast theme must derive distinct higher-contrast roles"
        );
    }

    #[test]
    fn clamps_restored_window_size_to_display_bounds_respecting_minimums() {
        let laptop_1080p_150 = Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(720.0)),
        };
        let (w, h) = clamp_window_size_to_display(2400.0, 1500.0, Some(laptop_1080p_150));
        assert!(w <= 1280.0 - DISPLAY_FIT_MARGIN_X_PX);
        assert!(h <= 720.0 - DISPLAY_FIT_MARGIN_Y_PX);
        assert!(w >= MIN_WINDOW_WIDTH_PX);
        assert!(h >= MIN_WINDOW_HEIGHT_PX);

        // Smaller than min still respects MIN_WINDOW_WIDTH/HEIGHT.
        let (min_w, min_h) = clamp_window_size_to_display(400.0, 300.0, Some(laptop_1080p_150));
        assert_eq!(min_w, MIN_WINDOW_WIDTH_PX);
        assert_eq!(min_h, MIN_WINDOW_HEIGHT_PX);
    }
}
