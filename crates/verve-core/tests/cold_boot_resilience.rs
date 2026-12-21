//! Headless integration tests for A1 (`fix/windows-cold-boot-resilience`):
//! - Non-blocking `boot_service_retry` when `verve-service` returns `NotFound` for the first 3
//!   attempts while SCM reports `StartPending` or `Stopped { auto_start: true }` under 120 s uptime
//! - Immediate `ServiceUnavailable` reporting when SCM reports `NotInstalled` / `Disabled` or
//!   retries exhaust
//! - Unified `initial_bootstrap_settled` gate (bootstrap completion and 30 s fallback) staggering
//!   startup automatic update checks (including `--autostart` extra stagger)
//! - `handle_set_silent_start` honoring `AutoLaunchBackend::is_disabled_by_os()` without
//!   clobbering Task Manager disables
//! - One-shot `OsEvent::NetworkChanged` bootstrap retry after offline cold-boot failure

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use verve_compiler::CompilerPipeline;
use verve_config::{
    ConfigManager, LocalMachineConfig, ProfileEntry, ProfileSource, SyncableConfig,
};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, KernelTransitionState, ServiceStatus,
    UpdateCheckResult, UpdateChecker, UpdateStage,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyNode, ProxyTopology, RemoteKernelStatus, RemoteServiceInfo, RuleSnapshot,
    ServiceIpcClient, TelemetryKind, TelemetryStream,
};
use verve_sys::{
    AutoLaunchBackend, InMemoryAutoLaunchBackend, InMemorySystemProxyBackend, OsEvent, OsEventBus,
    WindowsServiceScmState,
};

const SAMPLE_PROFILE_YAML: &str = r#"
proxies:
  - name: tokyo-01
    type: ss
    server: 198.51.100.1
    port: 443
    cipher: aes-128-gcm
    password: secret
proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - tokyo-01
      - DIRECT
rules:
  - MATCH,Proxy
"#;

#[derive(Clone, Default)]
struct ColdBootTestKernel {
    fail_proxies: Arc<AtomicBool>,
}

impl ProxyKernel for ColdBootTestKernel {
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

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        if self.fail_proxies.load(Ordering::SeqCst) {
            return Err(KernelError::Timeout);
        }
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "tokyo-01".into(),
            ProxyNode {
                name: "tokyo-01".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: Some(28),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        Ok(ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("tokyo-01".into()),
                fixed: None,
                all: vec!["tokyo-01".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            }],
            nodes,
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
        Ok(28)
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
        Err(KernelError::Unsupported("telemetry unused in test"))
    }
}

/// Mock `ServiceIpcClient` that returns `io::ErrorKind::NotFound` for the first `fail_attempts`
/// connection attempts, then becomes ready and launches the kernel cleanly.
struct DelayedServiceIpc {
    fail_attempts: usize,
    attempts: AtomicUsize,
    running: AtomicBool,
    pid: AtomicU32,
}

impl DelayedServiceIpc {
    fn new(fail_attempts: usize) -> Self {
        Self {
            fail_attempts,
            attempts: AtomicUsize::new(0),
            running: AtomicBool::new(false),
            pid: AtomicU32::new(9000),
        }
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn not_found_err() -> KernelError {
        KernelError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "simulated cold-boot ERROR_FILE_NOT_FOUND (pipe not bound yet)",
        ))
    }
}

impl ServiceIpcClient for DelayedServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let seen = self.attempts.load(Ordering::SeqCst);
            if seen < self.fail_attempts {
                self.attempts.fetch_add(1, Ordering::SeqCst);
                return Err(Self::not_found_err());
            }
            let pid = self.pid.fetch_add(1, Ordering::SeqCst) + 1;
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

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let running = self.running.load(Ordering::SeqCst);
            if !running {
                let prev = self.attempts.fetch_add(1, Ordering::SeqCst);
                if prev < self.fail_attempts {
                    return Err(Self::not_found_err());
                }
            }
            Ok(RemoteKernelStatus {
                running,
                pid: running.then(|| self.pid.load(Ordering::SeqCst)),
                ctrl_endpoint: None,
            })
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        _max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if self.attempts.load(Ordering::SeqCst) < self.fail_attempts {
                return Err(Self::not_found_err());
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteServiceInfo {
                status: RemoteKernelStatus {
                    running,
                    pid: running.then(|| self.pid.load(Ordering::SeqCst)),
                    ctrl_endpoint: None,
                },
                protocol_version: Some(1),
                service_version: Some(env!("CARGO_PKG_VERSION").into()),
                supports_stage_runtime: true,
                supports_graceful_stop: true,
                ..RemoteServiceInfo::default()
            })
        })
    }
}

struct CountingUpdateChecker {
    calls: AtomicUsize,
}

impl CountingUpdateChecker {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl UpdateChecker for CountingUpdateChecker {
    fn check_latest<'a>(
        &'a self,
        current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        let current = current_version.to_owned();
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(UpdateCheckResult {
                current_version: current.clone(),
                latest_version: current,
                release_notes: Some(String::new()),
                release_url: "https://example.invalid/releases/latest".into(),
                published_at: None,
                has_update: false,
                installer_asset: None,
            })
        })
    }
}

fn setup_profile_and_fake_binary(
    root: &Path,
    service_mode_enabled: bool,
    system_proxy_enabled: bool,
) -> (ConfigManager, std::path::PathBuf) {
    let manager = ConfigManager::open(root).expect("open config manager");
    let fake_bin = root.join("mihomo-test.exe");
    std::fs::write(&fake_bin, b"fake-mihomo-binary").expect("write fake kernel binary");

    let profile_path = manager.profiles_dir().join("p1.yaml");
    std::fs::write(&profile_path, SAMPLE_PROFILE_YAML).expect("write profile yaml");

    let mut syncable = SyncableConfig::default();
    syncable.profiles.push(ProfileEntry {
        id: "p1".into(),
        name: "Default".into(),
        file_name: "p1.yaml".into(),
        source: ProfileSource::Local,
        merge_file_name: None,
        script_file_name: None,
    });
    syncable.active_profile_id = Some("p1".into());
    syncable.system_proxy_enabled = system_proxy_enabled;
    manager.save_syncable(&syncable).expect("save syncable");

    let local = LocalMachineConfig {
        service_mode_enabled,
        mihomo_binary_path: Some(fake_bin.clone()),
        auto_check_updates: true,
        ..LocalMachineConfig::default()
    };
    manager.save_local(&local).expect("save local");

    (manager, fake_bin)
}

#[tokio::test]
async fn boot_service_retry_recovers_after_three_not_found_without_blocking_or_red_fault() {
    let tmp = tempfile::tempdir().unwrap();
    let (manager, fake_bin) = setup_profile_and_fake_binary(tmp.path(), true, true);

    let service_ipc = Arc::new(DelayedServiceIpc::new(3));
    let sysproxy = Arc::new(InMemorySystemProxyBackend::default());
    let checker = Arc::new(CountingUpdateChecker::new());
    let kernel = Arc::new(ColdBootTestKernel::default());
    let endpoint = ControlEndpoint::default_for_session("cold-boot-retry-ok");

    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        supervisor,
        kernel,
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            auto_start_on_boot: true,
            auto_check_updates_on_boot: true,
            system_proxy_backend: Some(sysproxy),
            service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            update_checker: Some(Arc::clone(&checker) as Arc<dyn UpdateChecker>),
            boot_service_scm_probe: Some(Arc::new(|| {
                Some((
                    WindowsServiceScmState::StartPending,
                    Duration::from_secs(12),
                ))
            })),
            boot_service_retry_delays_override: Some(vec![Duration::from_millis(60); 6]),
            boot_service_retry_max_window_override: Some(Duration::from_secs(5)),
            bootstrap_settle_timeout_override: Some(Duration::from_secs(5)),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // During the initial NotFound backoff window, the coordinator loop stays responsive, holds
    // KernelTransitionState::Starting, reports zero error fault, and holds update checks behind
    // initial_bootstrap_settled.
    handle
        .bus()
        .set_confirm_on_exit(false)
        .await
        .expect("run_loop must remain non-blocking during boot_service_retry");

    let mid = handle.snapshot();
    if !mid.runtime.kernel_running {
        assert_eq!(
            mid.runtime.kernel_transition,
            KernelTransitionState::Starting
        );
        assert!(
            mid.runtime.active_fault(true).is_none(),
            "must not flash a red error fault while cold-boot retries are active: {:?}",
            mid.runtime.active_fault(true)
        );
        assert!(
            !handle.is_initial_bootstrap_settled(),
            "initial_bootstrap_settled must remain false while retrying"
        );
        assert_eq!(
            checker.calls(),
            0,
            "automatic startup update check must wait for initial_bootstrap_settled"
        );
    }

    // Wait for bootstrap settlement and kernel startup after the 3 NotFound failures.
    let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
    tokio::time::timeout(
        Duration::from_secs(4),
        settled_rx.wait_for(|settled| *settled),
    )
    .await
    .expect("timed out waiting for initial_bootstrap_settled")
    .expect("watch channel open");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle.snapshot();
        if snap.runtime.kernel_running
            && snap.runtime.system_proxy_enabled
            && snap.runtime.kernel_transition == KernelTransitionState::Idle
            && checker.calls() >= 1
        {
            assert!(snap.runtime.active_fault(true).is_none());
            assert_eq!(snap.runtime.update.stage, UpdateStage::UpToDate);
            assert!(service_ipc.attempts() >= 4);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected recovered kernel + sysproxy + post-settle update check; running={}, sysproxy={}, transition={:?}, fault={:?}, update_calls={}",
            snap.runtime.kernel_running,
            snap.runtime.system_proxy_enabled,
            snap.runtime.kernel_transition,
            snap.runtime.active_fault(true),
            checker.calls(),
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn boot_service_retry_aborts_immediately_when_scm_reports_not_installed_or_disabled() {
    for scm_state in [
        WindowsServiceScmState::NotInstalled,
        WindowsServiceScmState::Disabled,
        WindowsServiceScmState::Stopped { auto_start: false },
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (manager, fake_bin) = setup_profile_and_fake_binary(tmp.path(), true, false);
        let service_ipc = Arc::new(DelayedServiceIpc::new(10));
        let endpoint = ControlEndpoint::default_for_session("cold-boot-no-retry");
        let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            endpoint.as_str_lossy().into_owned(),
        ));

        let mut handle = AppCoordinator::spawn(
            manager,
            CompilerPipeline::default(),
            supervisor,
            Arc::new(ColdBootTestKernel::default()),
            CoordinatorConfig {
                control_endpoint: endpoint,
                kernel_binary_path: Some(fake_bin),
                auto_start_on_boot: true,
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
                auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
                boot_service_scm_probe: Some(Arc::new(move || {
                    Some((scm_state, Duration::from_secs(10)))
                })),
                boot_service_retry_delays_override: Some(vec![Duration::from_millis(200); 5]),
                ..Default::default()
            },
        )
        .expect("spawn coordinator");

        let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
        tokio::time::timeout(
            Duration::from_secs(2),
            settled_rx.wait_for(|settled| *settled),
        )
        .await
        .expect("must settle immediately when service is uninstalled/disabled")
        .unwrap();

        let snap = handle.snapshot();
        assert!(!snap.runtime.kernel_running);
        assert_eq!(snap.runtime.kernel_transition, KernelTransitionState::Idle);
        assert!(matches!(
            snap.runtime.service_status,
            ServiceStatus::Unavailable { .. }
        ));
        assert!(snap.runtime.active_fault(true).is_some());
        assert_eq!(
            service_ipc.attempts(),
            1,
            "SCM state {scm_state:?} must not trigger cold-boot retries"
        );

        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn boot_service_retry_surfaces_service_unavailable_when_window_exhausted() {
    let tmp = tempfile::tempdir().unwrap();
    let (manager, fake_bin) = setup_profile_and_fake_binary(tmp.path(), true, false);
    let service_ipc = Arc::new(DelayedServiceIpc::new(100));
    let endpoint = ControlEndpoint::default_for_session("cold-boot-exhaust");
    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        supervisor,
        Arc::new(ColdBootTestKernel::default()),
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            auto_start_on_boot: true,
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            boot_service_scm_probe: Some(Arc::new(|| {
                Some((
                    WindowsServiceScmState::Stopped { auto_start: true },
                    Duration::from_secs(20),
                ))
            })),
            boot_service_retry_delays_override: Some(vec![
                Duration::from_millis(15),
                Duration::from_millis(15),
            ]),
            boot_service_retry_max_window_override: Some(Duration::from_secs(2)),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
    tokio::time::timeout(
        Duration::from_secs(2),
        settled_rx.wait_for(|settled| *settled),
    )
    .await
    .expect("retries must exhaust and settle")
    .unwrap();

    let snap = handle.snapshot();
    assert!(!snap.runtime.kernel_running);
    assert_eq!(snap.runtime.kernel_transition, KernelTransitionState::Idle);
    assert!(matches!(
        snap.runtime.service_status,
        ServiceStatus::Unavailable { .. }
    ));
    assert!(snap.runtime.active_fault(true).is_some());
    assert_eq!(service_ipc.attempts(), 3);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn initial_bootstrap_settled_fallback_and_autostart_update_stagger() {
    let tmp = tempfile::tempdir().unwrap();
    let (manager, fake_bin) = setup_profile_and_fake_binary(tmp.path(), true, false);
    let service_ipc = Arc::new(DelayedServiceIpc::new(100));
    let checker = Arc::new(CountingUpdateChecker::new());
    let endpoint = ControlEndpoint::default_for_session("settle-fallback");
    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));

    let started = Instant::now();
    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        supervisor,
        Arc::new(ColdBootTestKernel::default()),
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            auto_start_on_boot: true,
            auto_check_updates_on_boot: true,
            launched_at_login: true,
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            update_checker: Some(Arc::clone(&checker) as Arc<dyn UpdateChecker>),
            boot_service_scm_probe: Some(Arc::new(|| {
                Some((
                    WindowsServiceScmState::StartPending,
                    Duration::from_secs(10),
                ))
            })),
            boot_service_retry_delays_override: Some(vec![Duration::from_secs(5); 3]),
            boot_service_retry_max_window_override: Some(Duration::from_secs(20)),
            bootstrap_settle_timeout_override: Some(Duration::from_millis(80)),
            autostart_update_check_delay_override: Some(Duration::from_millis(120)),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Safety fallback settles `initial_bootstrap_settled` even while service retry is still waiting.
    let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
    tokio::time::timeout(
        Duration::from_secs(2),
        settled_rx.wait_for(|settled| *settled),
    )
    .await
    .expect("bootstrap_settle_timeout_override must force-settle the gate")
    .unwrap();

    // 2. Under `--autostart` (`launched_at_login`), update check is staggered after settlement.
    assert_eq!(
        checker.calls(),
        0,
        "autostart update check must wait for stagger delay after settlement"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if checker.calls() >= 1 {
            assert!(
                started.elapsed() >= Duration::from_millis(150),
                "expected combined settle fallback + autostart stagger delay"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for staggered autostart update check"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn set_silent_start_respects_os_task_manager_disabled_state() {
    let tmp = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(tmp.path()).unwrap();
    let local = LocalMachineConfig {
        auto_launch: true,
        silent_start: false,
        ..LocalMachineConfig::default()
    };
    manager.save_local(&local).unwrap();

    let autolaunch = Arc::new(InMemoryAutoLaunchBackend::new(true));
    autolaunch.set_disabled_by_os(true);

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(ColdBootTestKernel::default()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("silent-start-respects-os"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::clone(&autolaunch) as Arc<dyn AutoLaunchBackend>),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Toggling silent_start must NOT re-enable or clobber Task Manager's disabled flag.
    handle.bus().set_silent_start(true).await.unwrap();
    assert!(handle.snapshot().settings.local.silent_start);
    assert!(
        autolaunch.is_disabled_by_os().unwrap(),
        "set_silent_start must preserve OS Task Manager disabled flag"
    );
    assert!(!autolaunch.is_enabled().unwrap());
    assert_eq!(autolaunch.enable_calls(), 0);

    // Once re-approved in OS Task Manager, toggling silent_start refreshes the Run entry.
    autolaunch.set_disabled_by_os(false);
    handle.bus().set_silent_start(false).await.unwrap();
    assert!(!handle.snapshot().settings.local.silent_start);
    assert_eq!(autolaunch.enable_calls(), 1);
    assert!(autolaunch.is_enabled().unwrap());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_cold_boot_failure_retries_once_on_first_network_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let (manager, fake_bin) = setup_profile_and_fake_binary(tmp.path(), false, false);
    let kernel = Arc::new(ColdBootTestKernel {
        fail_proxies: Arc::new(AtomicBool::new(true)),
    });
    let os_events = OsEventBus::default();
    let endpoint = ControlEndpoint::default_for_session("offline-boot-net-retry");

    // Use Service supervisor backed by a ready client so DirectProcessSupervisor doesn't try to
    // execute the fake binary file on Windows.
    let service_ipc = Arc::new(DelayedServiceIpc::new(0));
    let mut local = manager.load_local().unwrap();
    local.service_mode_enabled = true;
    manager.save_local(&local).unwrap();

    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        supervisor,
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            startup_timeout: Duration::from_millis(80),
            auto_start_on_boot: true,
            launched_at_login: true,
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            service_ipc_client: Some(Arc::clone(&service_ipc) as Arc<dyn ServiceIpcClient>),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            os_events: Some(os_events.clone()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Wait for initial offline boot attempt to fail and settle.
    let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
    tokio::time::timeout(
        Duration::from_secs(2),
        settled_rx.wait_for(|settled| *settled),
    )
    .await
    .expect("initial failed boot must settle")
    .unwrap();
    assert!(!handle.snapshot().runtime.kernel_running);

    // Network comes online (DHCP completes): first `NetworkChanged` triggers one-shot boot retry.
    kernel.fail_proxies.store(false, Ordering::SeqCst);
    os_events.emit(OsEvent::NetworkChanged);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if handle.snapshot().runtime.kernel_running {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected NetworkChanged to compensate failed cold boot; fault={:?}",
            handle.snapshot().runtime.active_fault(true)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    handle.shutdown().await.unwrap();
}
