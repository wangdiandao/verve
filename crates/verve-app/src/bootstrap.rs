//! Application bootstrap: CLI/env resolution, crash-record panic hook, single-instance lock,
//! Tokio + coordinator startup, OS power/network monitoring, deep-link forwarding, GPUI
//! `QuitMode::Explicit` lifecycle, and tray registration.
//!
//! Debug builds use their own data directory, single-instance identity, and Mihomo control pipe
//! (see [`verve_core::config::is_dev_build`]) so they can run next to an installed release.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, AppContext, Entity, Global, QuitMode, TaskExt as _};
use gpui_material::MaterialRoot;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use verve_core::config::{ConfigManager, instance_app_id, is_dev_build};
use verve_core::kernel::{ControlEndpoint, ServiceIpcClient};
use verve_core::sys::{
    ActivationListener, HotkeyAction, OsEvent, OsEventBus, PowerNetMonitor, SingleInstanceGuard,
    create_platform_tray_with_rich_actions, default_activation_endpoint,
    extract_deep_link_from_args, notify_primary_instance_with_url,
};
use verve_core::{
    CommandBus, CoreError, MihomoCoordinatorBuilder, ProtocolServiceIpcClient, SnapshotStore,
    default_service_ipc_endpoint,
};
use verve_ui_kit::{apply_theme, init_ui_kit};

use crate::bridge::{CommandDispatcher, TelemetrySource, UiStore};
use crate::shell::{
    AppDataDir, AppShell, PendingCrashNotice, TrayController,
    build_theme_from_settings_with_contrast, default_main_window_options_with_size,
    resolve_saved_window_size,
};

/// Application-lifetime GPUI global retaining the strong [`Entity<TrayController>`] handle so
/// the tray controller, native tray icon, and OS event handlers are never garbage-collected
/// after the startup callback returns.
struct AppTray(#[allow(dead_code)] Entity<TrayController>);

impl Global for AppTray {}

/// Resolves the application data directory from `--data-dir`, `VERVE_DATA_DIR`, the portable
/// `<exe dir>\data` (when a `.portable` marker sits next to the executable), or platform defaults.
pub fn resolve_data_dir_from_args<I, S>(args: I) -> PathBuf
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        if let Some(val) = s.strip_prefix("--data-dir=") {
            if !val.trim().is_empty() {
                return PathBuf::from(val);
            }
        } else if s == "--data-dir"
            && let Some(next) = iter.next()
        {
            return PathBuf::from(next.as_ref());
        }
    }

    if let Some(env_dir) = std::env::var_os("VERVE_DATA_DIR")
        && !env_dir.is_empty()
    {
        return PathBuf::from(env_dir);
    }

    ConfigManager::default_data_dir().unwrap_or_else(|| std::env::temp_dir().join("verve"))
}

/// Returns `true` when CLI arguments request silent tray startup (`--silent` or `-s`).
pub fn resolve_silent_start_from_args<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .skip(1)
        .any(|arg| matches!(arg.as_ref(), "--silent" | "-s"))
}

/// Returns `true` when CLI arguments indicate OS login auto-launch (`--autostart`).
pub fn resolve_autostart_from_args<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .skip(1)
        .any(|arg| arg.as_ref() == "--autostart")
}

/// Decides whether Verve should remain hidden in the system tray at startup.
///
/// Even when silent start is configured or requested via `--silent`, falls back to opening the
/// main window if `tray_is_native` is `false` (for example after Explorer tray creation failed and
/// fell back to [`verve_core::sys::HeadlessTrayBackend`]), preventing an unreachable ghost process.
pub const fn should_start_silently(
    cli_silent: bool,
    config_silent_start: bool,
    has_initial_deep_link: bool,
    tray_is_native: bool,
) -> bool {
    (cli_silent || config_silent_start) && !has_initial_deep_link && tray_is_native
}

fn init_logging(data_dir: &Path) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let logs_dir = data_dir.join("logs");
    if std::fs::create_dir_all(&logs_dir).is_ok() {
        let appender = tracing_appender::rolling::daily(&logs_dir, "verve.log");
        let (file_writer, guard) = tracing_appender::non_blocking(appender);
        let stderr_layer = tracing_subscriber::fmt::layer();
        let file_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(file_writer);
        if tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .with(file_layer)
            .try_init()
            .is_ok()
        {
            return Some(guard);
        }
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
    None
}

struct BootBackend {
    bus: CommandBus,
    snapshots: Arc<SnapshotStore>,
    telemetry: Arc<dyn TelemetrySource>,
    shutdown_fn: Box<dyn FnOnce(&tokio::runtime::Runtime) + Send>,
}

fn spawn_backend(
    data_dir: &Path,
    os_events: OsEventBus,
    launched_at_login: bool,
) -> Result<BootBackend, CoreError> {
    let service_ipc_client: Arc<dyn ServiceIpcClient> =
        Arc::new(ProtocolServiceIpcClient::new(default_service_ipc_endpoint()));
    let mut builder = MihomoCoordinatorBuilder::new(data_dir)
        .service_ipc_client(service_ipc_client)
        .os_events(os_events)
        .auto_start_on_boot(true)
        .auto_check_updates_on_boot(true)
        .launched_at_login(launched_at_login);
    if is_dev_build() {
        // `verve-mihomo-default` belongs to an installed release that may run alongside.
        builder = builder.control_endpoint(ControlEndpoint::default_for_session("dev"));
    }
    let mut handle = builder.spawn_or_idle()?;

    let bus = handle.bus().clone();
    let snapshots = Arc::clone(handle.snapshots());
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let shutdown_fn = Box::new(move |rt: &tokio::runtime::Runtime| {
        rt.block_on(async move {
            let _ = handle.shutdown().await;
        });
    });
    Ok(BootBackend {
        bus,
        snapshots,
        telemetry,
        shutdown_fn,
    })
}

#[cfg(all(windows, not(debug_assertions)))]
fn show_windows_fatal_error_box(title: &str, message: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;

    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }

    let wide_title: Vec<u16> = OsStr::new(title)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_message: Vec<u16> = OsStr::new(message)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide_message` and `wide_title` are valid NUL-terminated UTF-16 buffers that outlive
    // the synchronous Win32 `MessageBoxW` call, and `hwnd` may be null for an unowned modal dialog.
    unsafe {
        let _ = MessageBoxW(
            std::ptr::null_mut(),
            wide_message.as_ptr(),
            wide_title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn format_fatal_startup_error(summary: &str, data_dir: &Path) -> String {
    let logs_dir = data_dir.join("logs");
    format!("{summary}\n\nLogs: {}", logs_dir.display())
}

fn report_fatal_startup_error(summary: &str, data_dir: &Path) {
    let message = format_fatal_startup_error(summary, data_dir);
    tracing::error!("{message}");
    #[cfg(all(windows, not(debug_assertions)))]
    show_windows_fatal_error_box("Verve", &message);
}

fn extract_panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected fatal error".to_owned()
    }
}

/// Launches the desktop Verve application with single-instance lock, Tokio core, GPUI shell, and tray.
pub fn run_desktop_app() {
    let args: Vec<String> = std::env::args().collect();
    let data_dir = resolve_data_dir_from_args(&args);
    let cli_silent = resolve_silent_start_from_args(&args);
    let cli_autostart = resolve_autostart_from_args(&args);
    let initial_deep_link = extract_deep_link_from_args(&args);
    let _log_guard = init_logging(&data_dir);
    crate::crash::install_panic_hook(data_dir.join("logs"));

    let app_id = instance_app_id();
    let activation_endpoint = default_activation_endpoint(app_id);
    let _instance_guard = match SingleInstanceGuard::try_acquire(app_id) {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => {
            // Secondary instance: use a single-threaded Tokio runtime solely to notify the
            // primary instance (forwarding any clash:// deep-link URL) without spinning up a
            // multi-thread worker pool.
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async {
                    let _ = notify_primary_instance_with_url(
                        &activation_endpoint,
                        initial_deep_link.as_deref(),
                    )
                    .await;
                });
            }
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "single-instance lock failed; continuing");
            None
        }
    };

    // Only the primary instance offers crash records from previous runs.
    // Acknowledgement (`runtime/crash-notice.ack`) is deferred until the crash banner is actually
    // rendered in an opened window (or dismissed) so `silent_start` never silently eats a crash.
    let crash_notice = crate::crash::find_unreported_crash(&data_dir);

    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    // The GUI has its own executor. Keep the I/O pool small on many-core desktops.
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        let workers = std::thread::available_parallelism().map_or(1, usize::from);
        runtime.worker_threads(workers.min(4));
    }
    let tokio_rt = match runtime.enable_all().build() {
        Ok(rt) => rt,
        Err(err) => {
            report_fatal_startup_error(
                &format!("Failed to initialize background runtime: {err}"),
                &data_dir,
            );
            return;
        }
    };

    let os_events = OsEventBus::default();
    let mut os_rx = os_events.subscribe();
    let mut deep_link_rx = os_events.subscribe_deep_links();
    let session_ending_handled = Arc::new(AtomicBool::new(false));

    let mut power_net_monitor = match PowerNetMonitor::start(os_events.clone()) {
        Ok(monitor) => Some(monitor),
        Err(err) => {
            tracing::warn!(error = %err, "failed to start OS power/network monitor");
            None
        }
    };

    let activation_listener = tokio_rt.block_on(async {
        match ActivationListener::start(&activation_endpoint, os_events.clone()).await {
            Ok(listener) => Some(listener),
            Err(err) => {
                tracing::warn!(error = %err, "failed to start activation listener");
                None
            }
        }
    });

    let backend = match tokio_rt
        .block_on(async { spawn_backend(&data_dir, os_events.clone(), cli_autostart) })
    {
        Ok(backend) => backend,
        Err(err) => {
            report_fatal_startup_error(
                &format!("Failed to initialize Verve backend: {err}"),
                &data_dir,
            );
            if let Some(mut monitor) = power_net_monitor.take() {
                monitor.shutdown();
            }
            if let Some(listener) = activation_listener {
                tokio_rt.block_on(listener.shutdown());
            }
            return;
        }
    };

    let bus = backend.bus;
    let snapshots = backend.snapshots;
    let telemetry = backend.telemetry;
    let tokio_handle = tokio_rt.handle().clone();

    let app_data_dir = data_dir.clone();
    let session_os_events = os_events.clone();
    let session_flag_for_app = Arc::clone(&session_ending_handled);
    let gpui_run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        gpui_platform::application()
            .with_quit_mode(QuitMode::Explicit)
            .run(move |cx: &mut App| {
                cx.set_global(AppDataDir(app_data_dir));
                cx.set_global(PendingCrashNotice(crash_notice));
                let initial_settings = snapshots.snapshot().settings.clone();
                let requested_silent = (cli_silent || initial_settings.local.silent_start)
                    && initial_deep_link.is_none();
                let initial_window_size = resolve_saved_window_size(&initial_settings.local);
                crate::i18n::apply_locale(&initial_settings.syncable.locale);
                let ui_ready = std::cell::Cell::new(false);

                let store = cx.new(|cx| {
                    UiStore::new(Arc::clone(&snapshots), telemetry, tokio_handle.clone(), cx)
                });
                let session_bus = bus.clone();
                let session_tokio = tokio_handle.clone();
                let commands = CommandDispatcher::new(bus, tokio_handle);

                let (tray_tx, tray_rx) = tokio::sync::mpsc::unbounded_channel();
                let (tray_rich_tx, tray_rich_rx) = tokio::sync::mpsc::unbounded_channel();
                let tray_backend = create_platform_tray_with_rich_actions(tray_tx, tray_rich_tx);
                let tray_is_native = tray_backend.is_native();
                let start_silently = should_start_silently(
                    cli_silent,
                    initial_settings.local.silent_start,
                    initial_deep_link.is_some(),
                    tray_is_native,
                );

                let open_store = store.clone();
                let open_commands = commands.clone();
                let open_window = Rc::new(move |cx: &mut App| {
                    // Re-sync against the current OS appearance and high-contrast preference when
                    // opening or reopening a window (e.g. after silent start or while hidden in tray).
                    let current_settings = open_store.read(cx).settings().clone();
                    let initialized = ui_ready.get();
                    let contrast = if initialized {
                        gpui_material::sync_system_contrast(cx)
                    } else {
                        gpui_material::system_contrast()
                    };
                    let theme = build_theme_from_settings_with_contrast(
                        &current_settings,
                        cx.window_appearance(),
                        contrast,
                    );
                    if initialized {
                        apply_theme(theme, cx);
                    } else {
                        init_ui_kit(theme, cx);
                        verve_editor::init(cx);
                        ui_ready.set(true);
                    }
                    crate::i18n::sync_material_strings(cx);
                    crate::i18n::sync_editor_labels(cx);
                    let remembered = cx
                        .try_global::<crate::shell::window::LastWindowSize>()
                        .and_then(|g| g.0)
                        .or(initial_window_size);
                    let opts = default_main_window_options_with_size(cx, remembered);
                    let store = open_store.clone();
                    let commands = open_commands.clone();
                    MaterialRoot::open_window(opts, cx, move |window, cx| {
                        cx.new(|cx| AppShell::new(store, commands, window, cx))
                    })
                });

                let tray = cx.new(|cx| {
                    TrayController::new_with_rich_actions(
                        tray_backend,
                        tray_rx,
                        Some(tray_rich_rx),
                        store,
                        commands.clone(),
                        open_window,
                        None,
                        cx,
                    )
                });
                cx.set_global(AppTray(tray.clone()));
                let quit_tray = tray.downgrade();
                cx.set_global(crate::shell::AppQuitHandler(Rc::new(move |cx| {
                    let _ = quit_tray.update(cx, |ctrl, cx| ctrl.quit_immediately(cx));
                })));

                if start_silently {
                    tracing::info!("silent start active; staying resident in system tray");
                } else {
                    if requested_silent && !tray_is_native {
                        tracing::warn!(
                            "silent start requested, but native system tray is unavailable; opening main window to prevent an unreachable background process"
                        );
                    }
                    let open_task = tray.update(cx, |ctrl, cx| ctrl.show_or_focus_window(cx));
                    cx.spawn(async move |_| {
                        if let Err(err) = open_task.await {
                            tracing::error!(error = %err, "failed to open initial AppShell window");
                        }
                    })
                    .detach();
                }

                if let Some(url) = initial_deep_link {
                    tracing::info!("processing cold-start clash:// deep-link import");
                    commands.notify_info(rust_i18n::t!("profiles.importing_toast").into_owned());
                    commands.import_deep_link_with_feedback(url, Arc::clone(&snapshots));
                }

                let weak_tray = tray.downgrade();
                cx.spawn(async move |cx| {
                    loop {
                        match os_rx.recv().await {
                            Ok(OsEvent::ActivatePrimaryInstance) => {
                                if weak_tray
                                    .update(cx, |ctrl, cx| {
                                        ctrl.show_or_focus_window(cx).detach_and_log_err(cx);
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(OsEvent::HotkeyTriggered(HotkeyAction::ToggleWindow)) => {
                                if weak_tray
                                    .update(cx, |ctrl, cx| {
                                        ctrl.handle_action(
                                            verve_core::sys::TrayAction::ToggleWindow,
                                            cx,
                                        );
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(OsEvent::SessionEnding) => {
                                if !session_flag_for_app.swap(true, Ordering::SeqCst) {
                                    tracing::info!(
                                        "OS session ending received; coordinating urgent sysproxy cleanup and quit"
                                    );
                                    let cleanup_bus = session_bus.clone();
                                    let cleanup_task = session_tokio.spawn(async move {
                                        // If the coordinator already handled `SessionEnding`, this
                                        // returns promptly when the command channel closes; otherwise
                                        // it performs the urgent cleanup once within 2s.
                                        let _ = tokio::time::timeout(
                                            std::time::Duration::from_secs(2),
                                            cleanup_bus.session_ending(),
                                        )
                                        .await;
                                    });
                                    let _ = cleanup_task.await;
                                    session_os_events.notify_session_end_complete();
                                    cx.update(|cx| cx.quit());
                                }
                                break;
                            }
                            Ok(
                                OsEvent::HotkeyTriggered(_)
                                | OsEvent::WakeUp
                                | OsEvent::NetworkChanged,
                            ) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "OS event broadcast lagged; continuing");
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                })
                .detach();

                let weak_tray_dl = tray.downgrade();
                let dl_commands = commands.clone();
                let dl_snapshots = Arc::clone(&snapshots);
                cx.spawn(async move |cx| {
                    loop {
                        match deep_link_rx.recv().await {
                            Ok(url) => {
                                if weak_tray_dl
                                    .update(cx, |ctrl, cx| {
                                        ctrl.show_or_focus_window(cx).detach_and_log_err(cx);
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                                dl_commands.notify_info(
                                    rust_i18n::t!("profiles.importing_toast").into_owned(),
                                );
                                dl_commands.import_deep_link_with_feedback(
                                    url,
                                    Arc::clone(&dl_snapshots),
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(skipped, "deep-link broadcast lagged; continuing");
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                })
                .detach();
            });
    }));

    if session_ending_handled.load(Ordering::SeqCst) {
        os_events.notify_session_end_complete();
    }
    if let Some(mut monitor) = power_net_monitor.take() {
        monitor.shutdown();
    }
    if let Some(listener) = activation_listener {
        tokio_rt.block_on(listener.shutdown());
    }
    (backend.shutdown_fn)(&tokio_rt);

    if let Err(payload) = gpui_run {
        let reason = extract_panic_message(payload.as_ref());
        report_fatal_startup_error(
            &format!("Verve failed to initialize graphics or encountered a fatal error: {reason}"),
            &data_dir,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_silent_start_flag_from_cli_args() {
        assert!(!resolve_silent_start_from_args(["verve"]));
        assert!(resolve_silent_start_from_args(["verve", "--silent"]));
        assert!(resolve_silent_start_from_args(["verve", "-s"]));
        assert!(resolve_silent_start_from_args([
            "verve",
            "--data-dir",
            "/tmp/verve",
            "--silent"
        ]));
    }

    #[test]
    fn resolves_autostart_flag_from_cli_args() {
        assert!(!resolve_autostart_from_args(["verve"]));
        assert!(!resolve_autostart_from_args(["verve", "--silent"]));
        assert!(resolve_autostart_from_args(["verve", "--autostart"]));
        assert!(resolve_autostart_from_args([
            "verve",
            "--autostart",
            "--silent"
        ]));
    }

    #[test]
    fn headless_tray_backend_disables_silent_start_to_prevent_ghost_process() {
        use verve_core::sys::{HeadlessTrayBackend, TrayBackend};

        let (headless, _rx) = HeadlessTrayBackend::new();
        assert!(!headless.is_native());
        assert!(
            !should_start_silently(true, false, false, headless.is_native()),
            "CLI --silent with headless tray must open main window"
        );
        assert!(
            !should_start_silently(false, true, false, headless.is_native()),
            "config silent_start with headless tray must open main window"
        );
        assert!(
            should_start_silently(true, false, false, true),
            "CLI --silent with native tray stays hidden in tray"
        );
        assert!(
            !should_start_silently(true, true, true, true),
            "deep-link launch opens main window even with native tray"
        );
    }
}
