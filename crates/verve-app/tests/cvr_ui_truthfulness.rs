//! Headless `#[gpui::test]` integration suite verifying CVR UI truthfulness:
//! - `AppShell` runtime error (`last_error`) and `service_needs_repair` alert banners + actions.
//! - `SettingsView` service version/exit-reason/repair rendering and non-optimistic form feedback.
//! - `OverviewView` stopped-kernel System Proxy guard and truthful backend error toasts.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Bounds, ElementId, Entity, IntoElement, ParentElement, Render, Styled,
    TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
};
use verve_app::features::overview::OverviewView;
use verve_app::features::settings::{SettingsCategory, SettingsView};
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, ModalDialogHost, RouteId, ShellHandle,
    SideSheetHost, TelemetrySource, ToastNotification, UiStore, default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyTopology, RemoteKernelStatus, RuleSnapshot, ServiceIpcClient, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, ServiceControlBackend, ServiceErrorKind,
    ServiceStatus,
};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

static LOCALE_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct ConfigurableReloadKernel {
    fail_reload: Arc<AtomicBool>,
}

impl ProxyKernel for ConfigurableReloadKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(Some("mihomo v1.19.34".into()))
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        if self.fail_reload.load(Ordering::SeqCst) {
            return Err(KernelError::Protocol(
                "simulated backend reload rejection".into(),
            ));
        }
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(ProxyTopology {
            // Keep service restarts out of the empty-topology startup grace period.
            groups: vec![ProxyGroup {
                name: "GLOBAL".into(),
                kind: ProxyGroupKind::Select,
                now: Some("DIRECT".into()),
                fixed: None,
                all: vec!["DIRECT".into()],
                hidden: false,
                test_url: None,
            }],
            nodes: BTreeMap::new(),
        })
    }

    async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(30)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot {
            rules: Vec::new(),
            providers: Vec::new(),
        })
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
        Ok(())
    }

    async fn open_telemetry(&self, _kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

struct MockRunningServiceIpc {
    running: AtomicBool,
    fail_start: AtomicBool,
}

impl MockRunningServiceIpc {
    fn new(running: bool) -> Self {
        Self {
            running: AtomicBool::new(running),
            fail_start: AtomicBool::new(false),
        }
    }
}

impl ServiceIpcClient for MockRunningServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        let fail = self.fail_start.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                return Err(KernelError::Protocol(
                    "simulated service start error".into(),
                ));
            }
            self.running.store(true, Ordering::SeqCst);
            Ok(4242)
        })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async move {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        let running = self.running.load(Ordering::SeqCst);
        Box::pin(async move {
            Ok(RemoteKernelStatus {
                running,
                pid: running.then_some(4242),
                ctrl_endpoint: None,
            })
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        _max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[derive(Default)]
struct NoopServiceControlBackend;

impl ServiceControlBackend for NoopServiceControlBackend {
    fn install_service<'a>(
        &'a self,
        _trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn wait_until(
    cx: &mut TestAppContext,
    timeout: Duration,
    label: &str,
    mut pred: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        if pred(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for condition: {label}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn drain_toasts(rx: &async_channel::Receiver<ToastNotification>) -> Vec<ToastNotification> {
    let mut out = Vec::new();
    while let Ok(t) = rx.try_recv() {
        out.push(t);
    }
    out
}

fn window_options_with_size(width: f32, height: f32, cx: &gpui::App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        ..Default::default()
    }
}

struct ViewTestHost<V: Render + 'static> {
    view: Entity<V>,
    sheet_host: Entity<SideSheetHost>,
    confirm_host: Entity<ConfirmDialogHost>,
    modal_host: Entity<ModalDialogHost>,
}

impl<V: Render + 'static> Render for ViewTestHost<V> {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .child(self.view.clone())
            .child(self.sheet_host.clone())
            .child(self.confirm_host.clone())
            .child(self.modal_host.clone())
    }
}

#[gpui::test]
fn shell_surfaces_runtime_last_error_and_service_repair_banner_with_recovery_actions(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(ConfigurableReloadKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("ui-truth-shell"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let store = cx.update(|cx| {
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    // 1. Healthy baseline: no alert banner is rendered.
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(shell.read(cx).active_runtime_alert_message(cx).is_none());
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-runtime-alert-banner")
            )
            .is_none()
        );
    })
    .unwrap();

    // 2. Publish runtime.last_error: alert banner appears with actual error text + Restart Kernel & Kernel Settings buttons.
    snapshots.publish_runtime(|r| {
        r.kernel_running = false;
        r.last_error = Some("Mihomo exited unexpectedly with code 1".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives runtime.last_error",
        |cx| cx.read(|cx| store.read(cx).runtime().last_error.is_some()),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            shell.read(cx).active_runtime_alert_message(cx).as_deref(),
            Some("Mihomo exited unexpectedly with code 1")
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-runtime-alert-banner")
            )
            .is_some(),
            "runtime error banner must be rendered"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-restart-kernel")
            )
            .is_some(),
            "Restart Kernel action must be rendered for runtime errors"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-open-settings")
            )
            .is_some(),
            "Open Settings action must be rendered"
        );
    })
    .unwrap();

    // 3. Dismissing hides current alert until a new error or service_needs_repair arrives.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |s, cx| s.dismiss_runtime_alert(cx));
        let _ = window.draw(cx);
        assert!(shell.read(cx).active_runtime_alert_message(cx).is_none());
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-runtime-alert-banner")
            )
            .is_none()
        );
    })
    .unwrap();

    // 4. Transition to service_needs_repair = true: banner re-surfaces with Repair Service action!
    snapshots.publish_runtime(|r| {
        r.service_needs_repair = true;
        r.service_error_kind = Some(ServiceErrorKind::UnsupportedVersion);
        r.last_error = Some("protocol version mismatch: client v2 vs service v1".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives service_needs_repair",
        |cx| cx.read(|cx| store.read(cx).runtime().service_needs_repair),
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert_eq!(
            shell.read(cx).active_runtime_alert_message(cx).as_deref(),
            Some("protocol version mismatch: client v2 vs service v1")
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-repair-service")
            )
            .is_some(),
            "Repair Service action must be rendered when service_needs_repair is true"
        );

        // Quick navigation helper switches directly to Settings -> Kernel.
        shell.update(cx, |s, cx| {
            s.navigate_to_settings_category(SettingsCategory::Kernel, window, cx)
        });
        let _ = window.draw(cx);
        assert_eq!(shell.read(cx).active_route(), RouteId::Settings);
    })
    .unwrap();

    // 5. Service Mode enabled + service Unreachable (os error 2): alert banner renders Repair
    //    Service action rather than a futile Restart Kernel button.
    snapshots.publish_settings(|s| {
        s.local.service_mode_enabled = true;
    });
    snapshots.publish_runtime(|r| {
        r.kernel_running = false;
        r.service_needs_repair = false;
        r.service_status = ServiceStatus::Unavailable {
            reason: Some("kernel I/O error: os error 2".into()),
        };
        r.service_error_kind = Some(ServiceErrorKind::Unreachable);
        r.last_error = Some("kernel error: kernel I/O error: os error 2".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives unreachable service state in service mode",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.settings().local.service_mode_enabled
                    && s.runtime().service_error_kind == Some(ServiceErrorKind::Unreachable)
            })
        },
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-repair-service")
            )
            .is_some(),
            "Repair Service action must be rendered when service is unreachable in Service Mode"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-restart-kernel")
            )
            .is_none(),
            "Restart Kernel must not be primary action when service is unreachable in Service Mode"
        );
    })
    .unwrap();

    // Render cleanly in zh-CN as well.
    verve_app::i18n::apply_locale("zh-CN");
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn settings_service_repair_diagnostics_and_no_optimistic_saved_toast_on_backend_error(
    cx: &mut TestAppContext,
) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let fake_bin = dir.path().join("mihomo-stub.exe");
    std::fs::write(&fake_bin, b"stub").expect("write stub bin");

    let ctrl_ep = ControlEndpoint::default_for_session("ui-truth-settings");
    let kernel = Arc::new(ConfigurableReloadKernel::default());
    let service_ipc = Arc::new(MockRunningServiceIpc::new(false));
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::clone(&service_ipc) as _,
                "mihomo",
                "pipe://ui-truth-settings",
            )),
            Arc::clone(&kernel),
            CoordinatorConfig {
                control_endpoint: ctrl_ep,
                kernel_binary_path: Some(fake_bin),
                precheck_mixed_port: false,
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                service_control_backend: Some(Arc::new(NoopServiceControlBackend)),
                service_ipc_client: Some(Arc::clone(&service_ipc) as _),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    // Import, activate, and start the mock service-supervised kernel, then make reload_config fail!
    rt.block_on(async {
        handle
            .bus()
            .import_local_profile(
                "main",
                "Main",
                "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
        handle.bus().activate_profile("main").await.unwrap();
        handle.bus().set_service_mode(true).await.unwrap();
        handle.bus().start_kernel().await.unwrap();
    });
    kernel.fail_reload.store(true, Ordering::SeqCst);

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store = cx.update(|cx| {
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| window_options_with_size(1024.0, 760.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let app_shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell: ShellHandle = app_shell.read(cx).shell_handle().clone();
        let sheet_host = app_shell.read(cx).sheet_host().clone();
        let confirm_host = app_shell.read(cx).confirm_host().clone();
        let modal_host = app_shell.read(cx).modal_host().clone();
        let view = cx.new(|cx| SettingsView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ViewTestHost {
            view,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let settings_view = cx.read(|cx| host.read(cx).view.clone());

    // 1. Submit Network form while backend reload rejects -> MUST NOT emit green "Saved" toast!
    let _ = drain_toasts(&toast_rx);
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_mixed_port_draft("18888", window, cx);
            assert!(v.apply_network_form(window, cx));
            assert!(v.is_network_saving());
            // Duplicate submit while in flight is suppressed.
            assert!(!v.apply_network_form(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "network form finishes with backend error",
        |cx| cx.read(|cx| !settings_view.read(cx).is_network_saving()),
    );

    let network_toasts = drain_toasts(&toast_rx);
    assert!(
        network_toasts.iter().all(|t| t.is_error),
        "rejected network form must never emit a non-error Saved toast: {network_toasts:?}"
    );
    assert!(
        !network_toasts.is_empty(),
        "rejected network form must emit an error toast"
    );
    assert!(
        cx.read(|cx| settings_view.read(cx).network_apply_error().is_some()),
        "network_apply_error must record the backend rejection"
    );

    // 2. Enable DNS override and submit DNS form while backend reload rejects -> MUST NOT emit green "Saved" toast!
    snapshots.publish_settings(|s| {
        s.syncable.dns.enabled = true;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore sees dns.enabled = true",
        |cx| cx.read(|cx| store.read(cx).settings().syncable.dns.enabled),
    );
    let _ = drain_toasts(&toast_rx);
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.select_category(SettingsCategory::Kernel, cx);
            assert!(v.apply_dns_form(window, cx));
            assert!(v.is_dns_saving());
            assert!(!v.apply_dns_form(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "dns form finishes with backend error",
        |cx| cx.read(|cx| !settings_view.read(cx).is_dns_saving()),
    );

    let dns_toasts = drain_toasts(&toast_rx);
    assert!(
        dns_toasts.iter().all(|t| t.is_error),
        "rejected DNS form must never emit a non-error Saved toast: {dns_toasts:?}"
    );
    assert!(
        !dns_toasts.is_empty(),
        "rejected DNS form must emit an error toast"
    );
    assert!(cx.read(|cx| settings_view.read(cx).dns_apply_error().is_some()));

    // 2b. Kernel form with valid non-reload field persists and emits Saved toast ONLY after backend replies Ok.
    let _ = drain_toasts(&toast_rx);
    cx.update_window(window, |_, window, cx| {
        settings_view.update(cx, |v, cx| {
            v.set_delay_timeout_draft("4200", window, cx);
            assert!(v.apply_kernel_form(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();
    wait_until(
        cx,
        Duration::from_secs(3),
        "kernel form finishes with Ok",
        |cx| cx.read(|cx| !settings_view.read(cx).is_kernel_saving()),
    );
    let kernel_toasts = drain_toasts(&toast_rx);
    assert!(
        kernel_toasts.iter().any(|t| !t.is_error),
        "accepted kernel form must emit Saved toast after backend confirmation: {kernel_toasts:?}"
    );
    assert!(cx.read(|cx| settings_view.read(cx).kernel_apply_error().is_none()));

    // 3. Publish v2 service metadata, exit reason, and service_needs_repair -> verify Settings UI surfaces them.
    snapshots.publish_runtime(|r| {
        r.service_status = ServiceStatus::Unavailable {
            reason: Some("untrusted mihomo binary path".into()),
        };
        r.service_version = Some("0.1.0-v2".into());
        r.service_needs_repair = true;
        r.service_error_kind = Some(ServiceErrorKind::UntrustedBinary);
        r.service_supports_staging = true;
        r.service_restart_count = 2;
        r.service_last_exit_reason = Some("wintun init failed: Access is denied".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives service repair metadata",
        |cx| {
            cx.read(|cx| {
                let rt = store.read(cx).runtime();
                rt.service_needs_repair && rt.service_last_exit_reason.is_some()
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        // Kernel category shows Start/Stop, Restart, and last exit reason.
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-kernel-power-toggle")
            )
            .is_some()
        );
        assert!(
            gpui_base::test_support::find(window, &[], &ElementId::from("settings-kernel-restart"))
                .is_some()
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-kernel-service-last-exit-reason")
            )
            .is_some()
        );

        // Network category shows service metadata (including mismatched service version), repair banner,
        // last exit reason, and Repair button.
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Network, cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-metadata-row")
            )
            .is_some(),
            "service metadata row must render when mismatched version/staging/restarts exist"
        );
        #[cfg(feature = "test-support")]
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-version-pill")
            )
            .is_some(),
            "mismatched service version pill must be shown"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-repair-banner")
            )
            .is_some()
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-last-exit-reason")
            )
            .is_some()
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-install")
            )
            .is_some()
        );

        // Dismissing the exit-reason banner hides it across both Network and Kernel categories.
        settings_view.update(cx, |v, cx| v.dismiss_service_last_exit_reason(cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-last-exit-reason")
            )
            .is_none(),
            "dismissed last exit reason banner must hide in Network settings"
        );
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Kernel, cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-kernel-service-last-exit-reason")
            )
            .is_none(),
            "dismissed last exit reason banner must stay hidden in Kernel settings"
        );
    })
    .unwrap();

    // 3b. Benign intentional stop ("stopped by client request") is never shown as a warning banner.
    snapshots.publish_runtime(|r| {
        r.service_last_exit_reason = Some("stopped by client request".into());
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives benign client-stop exit reason",
        |cx| {
            cx.read(|cx| {
                store.read(cx).runtime().service_last_exit_reason.as_deref()
                    == Some("stopped by client request")
            })
        },
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-kernel-service-last-exit-reason")
            )
            .is_none(),
            "intentional client stop must not render a warning banner"
        );
        settings_view.update(cx, |v, cx| v.select_category(SettingsCategory::Network, cx));
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-last-exit-reason")
            )
            .is_none(),
            "intentional client stop must not render a warning banner in Network settings"
        );
    })
    .unwrap();

    // 4. Matching service version hides the redundant version pill while keeping other metadata pills.
    snapshots.publish_runtime(|r| {
        r.service_status = ServiceStatus::Available {
            running_pid: Some(4242),
        };
        r.service_version = Some(env!("CARGO_PKG_VERSION").into());
        r.service_needs_repair = false;
        r.service_error_kind = None;
        r.service_supports_staging = true;
        r.service_restart_count = 0;
        r.service_last_exit_reason = None;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives matching service version with staging enabled",
        |cx| {
            cx.read(|cx| {
                let rt = store.read(cx).runtime();
                !rt.service_needs_repair
                    && rt.service_version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
                    && rt.service_supports_staging
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        #[cfg(feature = "test-support")]
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-version-pill")
            )
            .is_none(),
            "matching service version pill must stay hidden"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-metadata-row")
            )
            .is_some(),
            "other service metadata pills (e.g. isolated staging) must remain visible"
        );
    })
    .unwrap();

    // 5. When only a matching service version is present (no staging or restarts), the metadata row is omitted.
    snapshots.publish_runtime(|r| {
        r.service_supports_staging = false;
        r.service_restart_count = 0;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives matching service version without other metadata",
        |cx| {
            cx.read(|cx| {
                let rt = store.read(cx).runtime();
                !rt.service_supports_staging && rt.service_restart_count == 0
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("settings-service-metadata-row")
            )
            .is_none(),
            "metadata row must be omitted when only matching service version is present"
        );
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async { handle.shutdown().await.unwrap() });
}

#[gpui::test]
fn overview_guards_system_proxy_when_stopped_and_surfaces_toggle_errors(cx: &mut TestAppContext) {
    let _locale_guard = LOCALE_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    verve_app::i18n::apply_locale("en-US");
    cx.background_executor.allow_parking();

    let dir = tempfile::tempdir().expect("tempdir");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut handle = rt.block_on(async {
        AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(ConfigurableReloadKernel::default()),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("ui-truth-overview"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .expect("spawn coordinator")
    });

    cx.update(|cx| {
        let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(light, cx);
        cx.set_reduce_motion(true);
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry_source: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());
    let toast_rx = commands.subscribe_toasts();
    let store = cx.update(|cx| {
        cx.new(|cx| {
            UiStore::new(
                Arc::clone(&snapshots),
                telemetry_source,
                rt.handle().clone(),
                cx,
            )
        })
    });

    use gpui_material::test::TestAppContextExt as _;

    let opts = cx.update(|cx| window_options_with_size(1080.0, 720.0, cx));
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let app_shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell: ShellHandle = app_shell.read(cx).shell_handle().clone();
        let sheet_host = app_shell.read(cx).sheet_host().clone();
        let confirm_host = app_shell.read(cx).confirm_host().clone();
        let modal_host = app_shell.read(cx).modal_host().clone();
        let view = cx.new(|cx| OverviewView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| ViewTestHost {
            view,
            sheet_host,
            confirm_host,
            modal_host,
        })
    });
    let overview = cx.read(|cx| host.read(cx).view.clone());

    // 1. With kernel stopped, both System Proxy and TUN switches are disabled and enabling either
    //    emits a truthful error toast.
    let _ = drain_toasts(&toast_rx);
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        let sw =
            gpui_base::test_support::find(window, &[], &ElementId::from("overview-system-proxy"))
                .expect("overview-system-proxy switch should be rendered");
        assert_eq!(
            sw.disabled(),
            Some(true),
            "overview-system-proxy switch must be disabled while kernel is stopped"
        );
        let tun = gpui_base::test_support::find(window, &[], &ElementId::from("overview-tun-mode"))
            .expect("overview-tun-mode switch should be rendered");
        assert_eq!(
            tun.disabled(),
            Some(true),
            "overview-tun-mode switch must be disabled while kernel is stopped"
        );

        let accepted = overview.update(cx, |v, cx| v.set_system_proxy(true, window, cx));
        assert!(!accepted);
        let tun_accepted = overview.update(cx, |v, cx| v.set_tun_enabled(true, window, cx));
        assert!(!tun_accepted);
    })
    .unwrap();

    let sysproxy_toasts = drain_toasts(&toast_rx);
    assert!(
        sysproxy_toasts.iter().filter(|t| t.is_error).count() >= 2,
        "attempting to enable System Proxy or TUN while stopped must emit error toasts: {sysproxy_toasts:?}"
    );
    assert!(!cx.read(|cx| store.read(cx).runtime().system_proxy_enabled));
    assert!(!cx.read(|cx| store.read(cx).runtime().tun_enabled));

    // 1b. When an active profile exists and the kernel is cleanly stopped (non-error), Overview
    //     shows an explicit stopped-kernel banner with a direct Start Kernel button.
    snapshots.publish_runtime(|r| {
        r.active_profile_id = Some("main".into());
        r.kernel_running = false;
        r.last_error = None;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore receives active profile while cleanly stopped",
        |cx| cx.read(|cx| store.read(cx).runtime().active_profile_id.is_some()),
    );
    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-kernel-stopped-banner")
            )
            .is_some(),
            "cleanly stopped kernel with active profile must show overview-kernel-stopped-banner"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("overview-stopped-start-kernel")
            )
            .is_some(),
            "stopped-kernel banner must provide a direct Start Kernel action button"
        );
    })
    .unwrap();
    snapshots.publish_runtime(|r| {
        r.active_profile_id = None;
    });
    wait_until(
        cx,
        Duration::from_secs(2),
        "UiStore clears active_profile_id before no-profile start test",
        |cx| cx.read(|cx| store.read(cx).runtime().active_profile_id.is_none()),
    );

    // 2. Starting kernel with no active profile emits real backend error and clears busy flag.
    let _ = drain_toasts(&toast_rx);
    cx.update_window(window, |_, window, cx| {
        overview.update(cx, |v, cx| {
            assert!(v.toggle_kernel_power(window, cx));
            assert!(v.is_kernel_lifecycle_busy());
            // Duplicate click while in flight is suppressed.
            assert!(!v.toggle_kernel_power(window, cx));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(2),
        "kernel power toggle completes and clears busy flag",
        |cx| cx.read(|cx| !overview.read(cx).is_kernel_lifecycle_busy()),
    );
    let power_toasts = drain_toasts(&toast_rx);
    assert!(
        power_toasts.iter().any(|t| t.is_error),
        "failed kernel start must surface backend error toast"
    );

    cx.update_window(window, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    rt.block_on(async { handle.shutdown().await.unwrap() });
}
