//! Headless `#[gpui::test]` integration suite verifying B7 UI flows:
//! - Overview TUN toggle opens a `ConfirmDialog` on `TunUnavailableReason::ServiceNotInstalled`
//!   and confirming completes `ServiceControlAction::InstallAndEnableTun`.
//! - `AppShell` runtime alert banner exposes `RecoveryAction::SwitchToDirectMode` in portable mode
//!   and switches `service_mode_enabled` back to `false` cleanly.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext, ElementId, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div,
};
use gpui_material::test::TestAppContextExt as _;
use verve_app::features::overview::OverviewView;
use verve_app::{
    AppShell, CommandDispatcher, ConfirmDialogHost, ShellHandle, TelemetrySource, UiStore,
    default_main_window_options,
};
use verve_core::compiler::CompilerPipeline;
use verve_core::config::ConfigManager;
use verve_core::kernel::{
    ConfigDiagnostic, DaemonIpcSupervisor, DirectProcessSupervisor, KernelCapabilities,
    KernelError, KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RemoteKernelStatus,
    RemoteServiceInfo, RemoteServicePolicy, RuleSnapshot, ServiceIpcClient, StagedRuntimePaths,
    TelemetryKind, TelemetryStream,
};
use verve_core::protocol::{PROTOCOL_VERSION, default_feature_flags};
use verve_core::sys::InMemorySystemProxyBackend;
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, RecoveryAction, ServiceControlAction,
    ServiceControlBackend, ServiceErrorKind,
};
use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

#[derive(Clone, Default)]
struct MockTunKernel {
    tun_active: Arc<Mutex<Option<bool>>>,
}

impl ProxyKernel for MockTunKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(Some("Mihomo Meta v1.19.35".into()))
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_tun_active(&self) -> Result<Option<bool>, KernelError> {
        Ok(*self.tun_active.lock().unwrap())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(ProxyTopology {
            groups: Vec::new(),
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
        Ok(15)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot::default())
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

struct MockService {
    installed: AtomicBool,
    running: AtomicBool,
    next_pid: AtomicU32,
    policy: Mutex<Option<RemoteServicePolicy>>,
}

impl MockService {
    fn new(installed: bool) -> Arc<Self> {
        Arc::new(Self {
            installed: AtomicBool::new(installed),
            running: AtomicBool::new(false),
            next_pid: AtomicU32::new(7100),
            policy: Mutex::new(None),
        })
    }
}

impl ServiceIpcClient for MockService {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "not installed".into(),
                });
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            self.running.store(true, Ordering::SeqCst);
            Ok(pid)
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

    fn restart_remote<'a>(
        &'a self,
        _config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            self.running.store(true, Ordering::SeqCst);
            Ok(pid)
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        _max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "not installed".into(),
                });
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteKernelStatus {
                running,
                pid: running.then(|| self.next_pid.load(Ordering::SeqCst)),
                ctrl_endpoint: None,
            })
        })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "not installed".into(),
                });
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteServiceInfo {
                protocol_version: Some(PROTOCOL_VERSION),
                service_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                feature_flags: default_feature_flags(),
                supports_stage_runtime: true,
                supports_graceful_stop: true,
                status: RemoteKernelStatus {
                    running,
                    pid: running.then(|| self.next_pid.load(Ordering::SeqCst)),
                    ctrl_endpoint: None,
                },
                last_exit_reason: None,
                restart_count: 0,
                staged_config_path: None,
                policy: self.policy.lock().unwrap().clone(),
            })
        })
    }

    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(Some(StagedRuntimePaths {
                config_path: config_path.to_path_buf(),
                work_dir: work_dir.to_path_buf(),
            }))
        })
    }
}

struct MockInstallBackend {
    svc: Arc<MockService>,
    kernel: Arc<MockTunKernel>,
}

impl ServiceControlBackend for MockInstallBackend {
    fn install_service<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        self.install_service_with_options(trusted_dirs, &[])
    }
    fn install_service_with_options<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
        allowed_sha256: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        let trusted_dirs = trusted_dirs.to_vec();
        let allowed_sha256 = allowed_sha256.to_vec();
        Box::pin(async move {
            *self.svc.policy.lock().unwrap() = Some(RemoteServicePolicy {
                trusted_dirs,
                allow_sha256: Vec::new(),
                pinned_sha256_count: u32::try_from(allowed_sha256.len()).unwrap_or(u32::MAX),
                runtime_dir: None,
            });
            self.svc.installed.store(true, Ordering::SeqCst);
            *self.kernel.tun_active.lock().unwrap() = Some(true);
            Ok(())
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            self.svc.installed.store(false, Ordering::SeqCst);
            Ok(())
        })
    }
}

struct OverviewHarness {
    view: Entity<OverviewView>,
    confirm_host: Entity<ConfirmDialogHost>,
}

impl Render for OverviewHarness {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .relative()
            .child(self.view.clone())
            .child(self.confirm_host.clone())
    }
}

fn wait_until(
    cx: &mut TestAppContext,
    timeout: Duration,
    label: &str,
    mut pred: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        cx.run_until_parked();
        if pred(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    cx.run_until_parked();
    assert!(pred(cx), "timed out waiting for: {label}");
}

#[gpui::test]
fn overview_tun_toggle_opens_install_confirm_dialog_and_completes_closure(cx: &mut TestAppContext) {
    if !verve_core::sys::PlatformCapabilities::current().requires_elevated_direct_tun()
        || verve_core::sys::is_process_elevated()
    {
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bin_path = dir.path().join(if cfg!(windows) {
        "mihomo.exe"
    } else {
        "mihomo"
    });
    std::fs::write(&bin_path, b"mihomo-ui-test").unwrap();

    let svc = MockService::new(false);
    let kernel = Arc::new(MockTunKernel::default());
    let backend = Arc::new(MockInstallBackend {
        svc: Arc::clone(&svc),
        kernel: Arc::clone(&kernel),
    });

    let mut handle = rt.block_on(async {
        let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
        let handle = AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::clone(&kernel),
            CoordinatorConfig {
                kernel_binary_path: Some(bin_path),
                service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
                service_control_backend: Some(backend),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .unwrap();
        handle
            .bus()
            .import_local_profile(
                "p1",
                "P1",
                "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .unwrap();
        handle.bus().activate_profile("p1").await.unwrap();
        handle.snapshots().publish_runtime(|r| {
            r.kernel_running = true;
            r.kernel_pid = Some(9999);
        });
        handle
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    cx.background_executor.allow_parking();
    cx.update(|cx| {
        let theme = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(theme, cx);
        cx.set_reduce_motion(true);
    });

    let store = cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx));
    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, host) = cx.open_material_window(opts, move |window, cx| {
        let app_shell = cx.new(|cx| AppShell::new(store_c.clone(), cmds_c.clone(), window, cx));
        let shell: ShellHandle = app_shell.read(cx).shell_handle().clone();
        let confirm_host = app_shell.read(cx).confirm_host().clone();
        let view = cx.new(|cx| OverviewView::new(store_c, cmds_c, shell, cx));
        cx.new(|_| OverviewHarness { view, confirm_host })
    });
    let overview = cx.read(|cx| host.read(cx).view.clone());
    let confirm_host = cx.read(|cx| host.read(cx).confirm_host.clone());

    // Toggling TUN without verve-service must open the install ConfirmDialog.
    cx.update_window(window, |_, window, cx| {
        assert!(overview.update(cx, |v, cx| v.set_tun_enabled(true, window, cx)));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "TUN install confirm dialog opens",
        |cx| cx.read(|cx| confirm_host.read(cx).is_open(cx)),
    );

    // Confirming triggers InstallAndEnableTun end-to-end.
    cx.update_window(window, |_, window, cx| {
        assert!(overview.update(cx, |v, cx| v.install_service_and_enable_tun(window, cx)));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(5),
        "InstallAndEnableTun promotes Service Mode and enables TUN",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.settings().local.service_mode_enabled
                    && s.settings().syncable.tun_enabled
                    && s.runtime().tun_enabled
            })
        },
    );

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}

#[gpui::test]
fn portable_shell_banner_renders_and_executes_switch_to_direct_mode(cx: &mut TestAppContext) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = MockService::new(false);
    let kernel = Arc::new(MockTunKernel::default());

    let mut handle = rt.block_on(async {
        let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
        let mut local = cfg_mgr.load_local().unwrap();
        local.service_mode_enabled = true;
        cfg_mgr.save_local(&local).unwrap();

        let handle = AppCoordinator::spawn(
            cfg_mgr,
            CompilerPipeline::default(),
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::clone(&svc) as Arc<dyn ServiceIpcClient>,
                "mihomo",
                "pipe",
            )),
            Arc::clone(&kernel),
            CoordinatorConfig {
                portable_mode: true,
                service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .unwrap();
        handle
            .bus()
            .service_action(ServiceControlAction::CheckStatus)
            .await
            .unwrap();
        handle
    });

    let snapshots = Arc::clone(handle.snapshots());
    let telemetry: Arc<dyn TelemetrySource> = Arc::new(handle.telemetry().clone());
    let commands = CommandDispatcher::new(handle.bus().clone(), rt.handle().clone());

    cx.background_executor.allow_parking();
    cx.update(|cx| {
        let theme = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
        init_ui_kit(theme, cx);
        cx.set_reduce_motion(true);
    });

    let store = cx.new(|cx| UiStore::new(snapshots, telemetry, rt.handle().clone(), cx));
    let opts = cx.read(default_main_window_options);
    let store_c = store.clone();
    let cmds_c = commands.clone();
    let (window, shell) = cx.open_material_window(opts, move |window, cx| {
        cx.new(|cx| AppShell::new(store_c, cmds_c, window, cx))
    });

    wait_until(
        cx,
        Duration::from_secs(3),
        "UiStore reflects portable missing-service fault",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                s.runtime()
                    .active_fault(s.settings().local.service_mode_enabled)
                    .is_some_and(|f| f.secondary_action == Some(RecoveryAction::SwitchToDirectMode))
            })
        },
    );

    cx.update_window(window, |_, window, cx| {
        let _ = window.draw(cx);
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &ElementId::from("shell-alert-switch-direct"),
            )
            .is_some(),
            "portable runtime alert banner must render Switch to Direct Mode button"
        );
        assert!(shell.update(cx, |s, cx| {
            s.trigger_alert_switch_to_direct_mode(window, cx)
        }));
    })
    .unwrap();

    wait_until(
        cx,
        Duration::from_secs(3),
        "SwitchToDirectMode disables Service Mode and clears runtime alert",
        |cx| {
            cx.read(|cx| {
                let s = store.read(cx);
                !s.settings().local.service_mode_enabled
                    && s.runtime()
                        .active_fault(s.settings().local.service_mode_enabled)
                        .is_none()
            })
        },
    );

    rt.block_on(async {
        handle.shutdown().await.unwrap();
    });
}
