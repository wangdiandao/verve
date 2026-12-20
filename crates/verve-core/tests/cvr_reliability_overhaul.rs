//! Comprehensive integration tests for Workstream D1 (`verve-core` reliability overhaul):
//! - Always-fresh compile on `StartKernel` after port/secret edits while stopped
//! - `StopKernel` disables System Proxy & clears `ProxiesSlice`; `SetSystemProxy(true)` rejected when stopped
//! - Watchdog consecutive IPC error threshold & Mihomo control-plane fallback
//! - Transactional Service Mode switch validation & Direct Mode fallback rollback
//! - TUN privilege gating in unprivileged Direct mode
//! - Transactional global overrides & quick-rule rollback on invalid config
//! - `ProtocolServiceIpcClient` timeouts, `StageRuntime` round-trip, v2 introspection, and structured errors
//! - Service Mode `StageRuntime` hot-reload path & clean-restart fallback
//! - `SessionEnding` urgent cleanup (sysproxy restore + kernel stop within hard 2s deadline)
//! - Remote subscription import automatic fallback to local proxy when kernel is running

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, ExternalControllerConfig};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchOptions, FetchedSubscription,
    FetchedSubscriptionDetails, OverrideTarget, ProtocolServiceIpcClient, ServiceErrorKind,
    ServiceStatus, SubscriptionFetcher,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyNode, ProxyTopology, RemoteKernelStatus, RemoteServiceInfo, RuleSnapshot,
    ServiceIpcClient, StagedRuntimePaths, TelemetryKind, TelemetryStream,
};
use verve_protocol::{
    IpcRequest, IpcResponse, KernelServiceStatus, MAX_FRAME_LEN, PROTOCOL_VERSION,
    ProtocolErrorCode, ServiceCapabilities, ServicePolicySummary, decode_frame,
    default_feature_flags, encode_frame,
};
use verve_sys::{InMemorySystemProxyBackend, OsEvent, OsEventBus, SystemProxySnapshot};

#[derive(Default)]
struct TestKernelState {
    secret: Mutex<Option<String>>,
    endpoint: Mutex<Option<ControlEndpoint>>,
    fail_version: AtomicBool,
    fail_next_reload: AtomicBool,
    fail_validate: AtomicBool,
    reloaded_paths: Mutex<Vec<PathBuf>>,
}

#[derive(Clone, Default)]
struct TestKernel {
    state: Arc<TestKernelState>,
}

impl ProxyKernel for TestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    fn set_secret(&self, secret: Option<String>) {
        *self.state.secret.lock().unwrap() = secret;
    }

    fn set_endpoint(&self, endpoint: ControlEndpoint) {
        *self.state.endpoint.lock().unwrap() = Some(endpoint);
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        if self.state.fail_version.load(Ordering::SeqCst) {
            return Err(KernelError::Timeout);
        }
        Ok(Some("Mihomo Meta v1.19.2".into()))
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        if self.state.fail_validate.load(Ordering::SeqCst) {
            return Err(vec![ConfigDiagnostic {
                line: Some(1),
                column: Some(1),
                message: "simulated mihomo -t preflight rejection".into(),
            }]);
        }
        Ok(())
    }

    async fn reload_config(&self, path: &Path) -> Result<(), KernelError> {
        self.state
            .reloaded_paths
            .lock()
            .unwrap()
            .push(path.to_path_buf());
        if self.state.fail_next_reload.swap(false, Ordering::SeqCst) {
            return Err(KernelError::Protocol("simulated reload failure".into()));
        }
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "tokyo-01".into(),
            ProxyNode {
                name: "tokyo-01".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: Some(42),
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
        Ok(25)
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

struct ConfigurableServiceIpc {
    running: AtomicBool,
    pid: AtomicU32,
    available: AtomicBool,
    fail_start: AtomicBool,
    fail_restart: AtomicBool,
    fail_status_with: Mutex<Option<String>>,
    stage_dir: Mutex<Option<PathBuf>>,
    stage_calls: AtomicUsize,
    restart_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    service_version: Mutex<Option<String>>,
}

impl Default for ConfigurableServiceIpc {
    fn default() -> Self {
        Self {
            running: AtomicBool::new(false),
            pid: AtomicU32::new(7000),
            available: AtomicBool::new(true),
            fail_start: AtomicBool::new(false),
            fail_restart: AtomicBool::new(false),
            fail_status_with: Mutex::new(None),
            stage_dir: Mutex::new(None),
            stage_calls: AtomicUsize::new(0),
            restart_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
            service_version: Mutex::new(Some(env!("CARGO_PKG_VERSION").to_owned())),
        }
    }
}

impl ServiceIpcClient for ConfigurableServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.available.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceUnavailable);
            }
            if self.fail_start.load(Ordering::SeqCst) {
                return Err(KernelError::Protocol(
                    "SpawnFailed: simulated privileged service spawn error".into(),
                ));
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
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(err_msg) = self.fail_status_with.lock().unwrap().clone() {
                return Err(KernelError::Protocol(err_msg));
            }
            if !self.available.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceUnavailable);
            }
            let running = self.running.load(Ordering::SeqCst);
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

    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(stage_root) = self.stage_dir.lock().unwrap().clone() else {
                return Ok(None);
            };
            self.stage_calls.fetch_add(1, Ordering::SeqCst);
            let _ = work_dir;
            let staged_cfg = stage_root.join(config_path.file_name().unwrap_or_default());
            Ok(Some(StagedRuntimePaths {
                config_path: staged_cfg,
                work_dir: stage_root,
            }))
        })
    }

    fn restart_remote<'a>(
        &'a self,
        _config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            self.restart_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_restart.load(Ordering::SeqCst) {
                self.running.store(false, Ordering::SeqCst);
                return Err(KernelError::Protocol(
                    "SpawnFailed: simulated restart failure".into(),
                ));
            }
            let pid = self.pid.fetch_add(1, Ordering::SeqCst) + 1;
            self.running.store(true, Ordering::SeqCst);
            Ok(pid)
        })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let status = self.query_remote_status().await?;
            Ok(RemoteServiceInfo {
                status,
                protocol_version: Some(PROTOCOL_VERSION),
                service_version: self.service_version.lock().unwrap().clone(),
                supports_stage_runtime: self.stage_dir.lock().unwrap().is_some(),
                supports_graceful_stop: true,
                feature_flags: default_feature_flags(),
                last_exit_reason: None,
                restart_count: 0,
                staged_config_path: None,
                policy: None,
            })
        })
    }
}

fn create_dummy_bin(dir: &Path) -> PathBuf {
    let bin = dir.join("dummy-mihomo.bin");
    std::fs::write(&bin, b"dummy").expect("write dummy bin");
    bin
}

#[tokio::test]
async fn start_kernel_always_recompiles_after_port_and_secret_changes_while_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let kernel = Arc::new(TestKernel::default());

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();
    let runtime_dir = cfg_mgr.runtime_dir();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://fresh-compile",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile(
            "p1",
            "Main",
            "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    let initial_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(initial_yaml.contains("mixed-port: 7897"));

    // Modify mixed_port and external-controller secret while kernel is STOPPED.
    handle
        .bus()
        .update_network_settings(19001, true, false, vec![])
        .await
        .unwrap();
    handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9099".into(),
            secret: "FreshSecret#2026".into(),
            cors_allow_origins: vec![],
            cors_allow_private_network: false,
        })
        .await
        .unwrap();

    // StartKernel MUST recompile `active.yaml` fresh even though `active.yaml` already existed!
    handle.bus().start_kernel().await.unwrap();
    let fresh_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(
        fresh_yaml.contains("mixed-port: 19001"),
        "StartKernel must recompile updated mixed-port into active.yaml"
    );
    assert!(
        fresh_yaml.contains("FreshSecret#2026"),
        "StartKernel must recompile updated secret into active.yaml"
    );
    assert_eq!(
        kernel.state.secret.lock().unwrap().as_deref(),
        Some("FreshSecret#2026")
    );

    // Stop, clear secret while stopped, and start again -> secret must be reset to None!
    handle.bus().stop_kernel().await.unwrap();
    handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: false,
            listen_addr: "127.0.0.1:9099".into(),
            secret: String::new(),
            cors_allow_origins: vec![],
            cors_allow_private_network: false,
        })
        .await
        .unwrap();
    *kernel.state.secret.lock().unwrap() = Some("stale-secret".into());

    handle.bus().start_kernel().await.unwrap();
    assert_eq!(
        *kernel.state.secret.lock().unwrap(),
        None,
        "StartKernel must unconditionally clear stale controller secret when disabled"
    );
    let cleared_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(!cleared_yaml.contains("FreshSecret#2026"));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_kernel_disables_sysproxy_and_clears_proxies_and_stopped_rejects_enable() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let kernel = Arc::new(TestKernel::default());
    let original = SystemProxySnapshot {
        enable: false,
        host: String::new(),
        port: 0,
        bypass: String::new(),
    };
    let sysproxy_backend = InMemorySystemProxyBackend::new(original.clone());

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://stop-clears",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .unwrap();

    // Stopped kernel must reject enabling system proxy.
    let err = handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect_err("SetSystemProxy(true) must be rejected when kernel is stopped");
    assert!(matches!(err, CoreError::Kernel(KernelError::NotRunning)));
    assert!(!sysproxy_backend.snapshot().enable);

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();

    assert!(handle.snapshot().runtime.system_proxy_enabled);
    assert!(sysproxy_backend.snapshot().enable);
    assert!(
        !handle.snapshot().proxies.groups.is_empty(),
        "proxies must be populated while running"
    );

    // Stopping kernel MUST disable OS System Proxy, set tun_enabled=false, and clear ProxiesSlice!
    handle.bus().stop_kernel().await.unwrap();
    let snap = handle.snapshot();
    assert!(!snap.runtime.kernel_running);
    assert!(!snap.runtime.system_proxy_enabled);
    assert!(!snap.runtime.tun_enabled);
    assert_eq!(sysproxy_backend.snapshot(), original);
    assert!(
        snap.proxies.groups.is_empty() && snap.proxies.nodes.is_empty(),
        "StopKernel must clear stale ProxiesSlice groups/nodes"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn watchdog_consecutive_ipc_error_threshold_and_control_plane_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let kernel = Arc::new(TestKernel::default());
    let sysproxy_backend = InMemorySystemProxyBackend::default();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://watchdog-ipc",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            kernel_watchdog_interval: Duration::from_millis(30),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(sysproxy_backend.snapshot().enable);

    // Phase 1: Service IPC fails transiently, BUT Mihomo `/version` still answers -> proxy stays alive!
    *ipc.fail_status_with.lock().unwrap() = Some("Timeout: pipe hiccup".into());
    tokio::time::sleep(Duration::from_millis(160)).await;
    let mid = handle.snapshot();
    assert!(
        mid.runtime.kernel_running && sysproxy_backend.snapshot().enable,
        "transient service IPC hiccup while Mihomo responds must NOT kill a working proxy"
    );
    assert!(matches!(
        mid.runtime.service_status,
        ServiceStatus::Unavailable { .. }
    ));

    // Phase 2: Mihomo ALSO stops answering -> after 3 consecutive IPC failures, watchdog confirms loss!
    kernel.state.fail_version.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(3);
    while handle.snapshot().runtime.kernel_running && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let after = handle.snapshot();
    assert!(
        !after.runtime.kernel_running,
        "watchdog must mark kernel stopped after 3 consecutive IPC failures"
    );
    assert!(
        !after.runtime.system_proxy_enabled && !sysproxy_backend.snapshot().enable,
        "watchdog must disable OS System Proxy immediately on confirmed IPC loss"
    );
    assert!(!after.runtime.tun_enabled);
    assert!(matches!(
        after.runtime.service_status,
        ServiceStatus::Unavailable { .. }
    ));
    assert!(after.proxies.groups.is_empty());
    assert!(
        after
            .runtime
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("consecutive checks")),
        "watchdog must publish clear last_error: {:?}",
        after.runtime.last_error
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_mode_switch_validates_reachability_and_rolls_back_to_direct_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    ipc.available.store(false, Ordering::SeqCst);
    let kernel = Arc::new(TestKernel::default());

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Enabling Service Mode while service is unreachable must fail WITHOUT persisting `true`.
    let err = handle
        .bus()
        .set_service_mode(true)
        .await
        .expect_err("enabling service mode with unreachable service must fail");
    assert!(err.to_string().contains("unavailable"));
    assert!(!handle.snapshot().settings.local.service_mode_enabled);
    assert!(matches!(
        handle.snapshot().runtime.service_status,
        ServiceStatus::Unavailable { .. }
    ));

    // 2. Service responds to probe, version mismatches -> rejected with `service_needs_repair = true`.
    ipc.available.store(true, Ordering::SeqCst);
    *ipc.service_version.lock().unwrap() = Some("0.0.1-old".into());
    let mismatch_err = handle
        .bus()
        .set_service_mode(true)
        .await
        .expect_err("version-mismatched service must be rejected");
    assert!(mismatch_err.to_string().contains("mismatch"));
    assert!(handle.snapshot().runtime.service_needs_repair);
    assert!(!handle.snapshot().settings.local.service_mode_enabled);

    // 3. Service probe succeeds, but starting kernel in Service Mode fails -> rolls back to Direct!
    *ipc.service_version.lock().unwrap() = Some(env!("CARGO_PKG_VERSION").to_owned());
    ipc.fail_start.store(true, Ordering::SeqCst);

    // Start a real short-lived Direct kernel? Use a long-sleeping script so Direct is genuinely running!
    #[cfg(windows)]
    let script_path = {
        let p = dir.path().join("stay-alive.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").unwrap();
        p
    };
    #[cfg(unix)]
    let script_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("stay-alive.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    handle
        .bus()
        .set_mihomo_binary_path(Some(script_path))
        .await
        .unwrap();
    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    assert!(handle.snapshot().runtime.kernel_running);

    let switch_err = handle
        .bus()
        .set_service_mode(true)
        .await
        .expect_err("failed service start must return error and fall back to Direct");
    assert!(switch_err.to_string().contains("SpawnFailed"));

    let snap = handle.snapshot();
    assert!(
        !snap.settings.local.service_mode_enabled,
        "failed Service Mode start must roll back local.service_mode_enabled = false"
    );
    assert!(
        snap.runtime.kernel_running,
        "Direct Mode fallback must recover a running kernel"
    );
    assert!(snap.runtime.last_error.is_some());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_privilege_gating_rejects_unprivileged_direct_mode_on_windows() {
    if !cfg!(windows) || verve_sys::is_process_elevated() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    ipc.available.store(false, Ordering::SeqCst);

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(TestKernel::default()),
        CoordinatorConfig {
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();

    let err = handle
        .bus()
        .set_tun_enabled(true)
        .await
        .expect_err("unprivileged Direct mode without ready service must reject TUN");
    assert!(err.to_string().contains("Verve Privileged Service"));
    assert!(!handle.snapshot().runtime.tun_enabled);
    assert!(!handle.snapshot().settings.syncable.tun_enabled);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn transactional_global_overrides_and_quick_rules_rollback_on_invalid_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let kernel = Arc::new(TestKernel::default());

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();

    // Save broken global merge YAML while global_merge_enabled is false.
    let report = handle
        .bus()
        .save_override_content(OverrideTarget::GlobalMerge, "proxies: [unclosed")
        .await
        .unwrap();
    assert!(!report.valid);

    // Enabling global merge must fail compilation and roll back BOTH snapshot and `settings.toml`!
    let err = handle
        .bus()
        .set_global_overrides_enabled(Some(true), None)
        .await
        .expect_err("broken global merge must fail enable");
    assert!(matches!(err, CoreError::Compile(_)));
    assert!(!handle.snapshot().profiles.global_merge_enabled);
    assert!(!handle.snapshot().settings.syncable.global_merge_enabled);
    let persisted = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert!(!persisted.global_merge_enabled);

    // Adding a quick rule when preflight validation fails must also roll back completely!
    kernel.state.fail_validate.store(true, Ordering::SeqCst);
    let qr_err = handle
        .bus()
        .add_quick_rule("DOMAIN,blocked.example,DIRECT")
        .await
        .expect_err("quick rule failing preflight must roll back");
    assert!(matches!(qr_err, CoreError::Compile(_)));
    assert!(handle.snapshot().profiles.quick_rules.is_empty());
    assert!(handle.snapshot().settings.syncable.quick_rules.is_empty());
    let persisted2 = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert!(persisted2.quick_rules.is_empty());

    handle.shutdown().await.unwrap();
}

async fn read_req<R: AsyncRead + Unpin>(reader: &mut R) -> Option<IpcRequest> {
    let mut hdr = [0u8; 4];
    if reader.read_exact(&mut hdr).await.is_err() {
        return None;
    }
    let len = u32::from_le_bytes(hdr) as usize;
    assert!(len <= MAX_FRAME_LEN);
    let mut frame = vec![0u8; 4 + len];
    frame[..4].copy_from_slice(&hdr);
    reader.read_exact(&mut frame[4..]).await.unwrap();
    Some(decode_frame(&frame).unwrap())
}

async fn write_resp<W: AsyncWrite + Unpin>(writer: &mut W, resp: &IpcResponse) {
    let bytes = encode_frame(resp).unwrap();
    writer.write_all(&bytes).await.unwrap();
    writer.flush().await.unwrap();
}

#[tokio::test]
async fn protocol_service_ipc_client_timeout_and_stage_runtime_and_v2_introspection() {
    let unique = format!(
        "verve-core-v2-ipc-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );

    #[cfg(windows)]
    let (_dir, endpoint) = (None::<tempfile::TempDir>, format!(r"\\.\pipe\{unique}"));
    #[cfg(not(windows))]
    let (_dir, endpoint) = {
        let d = tempfile::tempdir().unwrap();
        let ep = d
            .path()
            .join(format!("{unique}.sock"))
            .to_string_lossy()
            .into_owned();
        (Some(d), ep)
    };

    let server_ep = endpoint.clone();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        async fn handle_conn<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, hang: bool) {
            if hang {
                // Accept handshake but stall on the next request to trigger client read timeout.
                if let Some(IpcRequest::Handshake { .. }) = read_req(&mut stream).await {
                    write_resp(
                        &mut stream,
                        &IpcResponse::HandshakeAck {
                            server_proto_ver: PROTOCOL_VERSION,
                            capabilities: ServiceCapabilities::all(),
                            running_pid: None,
                            service_version: "0.1.0".into(),
                            feature_flags: default_feature_flags(),
                            policy: ServicePolicySummary::default(),
                        },
                    )
                    .await;
                    let _ = read_req(&mut stream).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                return;
            }
            while let Some(req) = read_req(&mut stream).await {
                let resp = match req {
                    IpcRequest::Handshake { .. } => IpcResponse::HandshakeAck {
                        server_proto_ver: PROTOCOL_VERSION,
                        capabilities: ServiceCapabilities::all(),
                        running_pid: Some(8888),
                        service_version: "0.1.0".into(),
                        feature_flags: default_feature_flags(),
                        policy: ServicePolicySummary::default(),
                    },
                    IpcRequest::StageRuntime {
                        config_path,
                        work_dir,
                    } => IpcResponse::RuntimeStaged {
                        config_path: work_dir
                            .join("isolated")
                            .join(config_path.file_name().unwrap_or_default()),
                        work_dir: work_dir.join("isolated"),
                    },
                    IpcRequest::QueryStatus => IpcResponse::Status(KernelServiceStatus {
                        running: true,
                        pid: Some(8888),
                        kernel_id: Some("mihomo".into()),
                        ctrl_endpoint: Some(r"\\.\pipe\mihomo-v2".into()),
                        last_exit_reason: Some("graceful stop".into()),
                        restart_count: 2,
                        staged_config_path: Some("/srv/isolated/active.yaml".into()),
                    }),
                    IpcRequest::RestartKernel { .. } => IpcResponse::KernelStarted {
                        pid: 8889,
                        ctrl_endpoint: r"\\.\pipe\mihomo-v2".into(),
                    },
                    _ => IpcResponse::Error {
                        code: ProtocolErrorCode::Unauthorized,
                        message: "peer rejected".into(),
                    },
                };
                write_resp(&mut stream, &resp).await;
            }
        }

        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let mut server = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&server_ep)
                .unwrap();
            let _ = ready_tx.send(());
            for idx in 0..4 {
                server.connect().await.unwrap();
                let conn = server;
                let hang = idx == 3;
                tokio::spawn(handle_conn(conn, hang));
                server = ServerOptions::new()
                    .first_pipe_instance(false)
                    .reject_remote_clients(true)
                    .create(&server_ep)
                    .unwrap();
            }
        }
        #[cfg(unix)]
        {
            let listener = tokio::net::UnixListener::bind(&server_ep).unwrap();
            let _ = ready_tx.send(());
            for idx in 0..4 {
                let (conn, _) = listener.accept().await.unwrap();
                let hang = idx == 3;
                tokio::spawn(handle_conn(conn, hang));
            }
        }
    });

    ready_rx.await.unwrap();

    let client = ProtocolServiceIpcClient::new(&endpoint).with_timeouts(
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_millis(120),
        Duration::from_millis(150),
    );

    // 1. StageRuntime round-trip
    let staged = client
        .stage_runtime(Path::new("/user/active.yaml"), Path::new("/user/runtime"))
        .await
        .expect("StageRuntime must succeed")
        .expect("ProtocolServiceIpcClient must return Some(StagedRuntimePaths)");
    assert_eq!(
        staged.config_path,
        PathBuf::from("/user/runtime/isolated/active.yaml")
    );
    assert_eq!(staged.work_dir, PathBuf::from("/user/runtime/isolated"));

    // 2. Rich v2 introspection via query_remote_service_info
    let info = client
        .query_remote_service_info()
        .await
        .expect("query_remote_service_info must succeed");
    assert_eq!(info.protocol_version, Some(PROTOCOL_VERSION));
    assert_eq!(info.service_version.as_deref(), Some("0.1.0"));
    assert!(info.supports_stage_runtime);
    assert!(info.supports_graceful_stop);
    assert_eq!(info.restart_count, 2);
    assert_eq!(info.last_exit_reason.as_deref(), Some("graceful stop"));

    // 3. RestartKernel round-trip
    let new_pid = client
        .restart_remote(Some(Path::new("/user/active.yaml")))
        .await
        .expect("restart_remote must succeed");
    assert_eq!(new_pid, 8889);

    // 4. Hung response triggers KernelError::Timeout (never deadlocks!)
    let started = Instant::now();
    let err = client
        .query_remote_status()
        .await
        .expect_err("hung pipe must time out");
    assert!(matches!(err, KernelError::Timeout));
    assert_eq!(
        ServiceErrorKind::from_kernel_error(&err),
        ServiceErrorKind::Timeout
    );
    assert!(started.elapsed() < Duration::from_secs(1));

    server_task.await.unwrap();
}

#[tokio::test]
async fn service_mode_hot_reload_uses_stage_runtime_and_falls_back_to_restart() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let staged_root = dir.path().join("service-private-runtime");
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    *ipc.stage_dir.lock().unwrap() = Some(staged_root.clone());
    let kernel = Arc::new(TestKernel::default());

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://stage-reload",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();

    // Hot-reload in Service Mode must call `stage_runtime` and pass the STAGED path to `reload_config`!
    handle
        .bus()
        .update_network_settings(19111, false, false, vec![])
        .await
        .unwrap();
    assert_eq!(ipc.stage_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        kernel.state.reloaded_paths.lock().unwrap().last().cloned(),
        Some(staged_root.join("active.yaml"))
    );

    // If staged hot-reload fails, coordinator falls back to clean remote restart!
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    handle
        .bus()
        .update_network_settings(19222, false, false, vec![])
        .await
        .unwrap();
    assert_eq!(ipc.stage_calls.load(Ordering::SeqCst), 2);
    assert_eq!(ipc.restart_calls.load(Ordering::SeqCst), 1);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_ending_disables_sysproxy_and_stops_kernel_within_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let kernel = Arc::new(TestKernel::default());
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let os_events = OsEventBus::default();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://session-end",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            os_events: Some(os_events.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(sysproxy_backend.snapshot().enable);

    os_events.emit(OsEvent::SessionEnding);
    let deadline = Instant::now() + Duration::from_secs(2);
    while (sysproxy_backend.snapshot().enable || handle.snapshot().runtime.kernel_running)
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(!sysproxy_backend.snapshot().enable);
    assert!(!handle.snapshot().runtime.kernel_running);
    assert!(ipc.stop_calls.load(Ordering::SeqCst) >= 1);
}

struct ProxyFallbackFetcher {
    observed_use_proxy: Mutex<Vec<(bool, u16)>>,
}

impl SubscriptionFetcher for ProxyFallbackFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async { Err(CoreError::Subscription("direct blocked".into())) })
    }

    fn fetch_detailed_with_options<'a>(
        &'a self,
        _url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.observed_use_proxy
                .lock()
                .unwrap()
                .push((options.use_proxy, options.proxy_port));
            if !options.use_proxy {
                return Err(CoreError::Subscription("direct connection reset".into()));
            }
            Ok(FetchedSubscriptionDetails::from(FetchedSubscription {
                raw_yaml: "rules:\n  - MATCH,DIRECT\n".into(),
                suggested_name: Some("ViaProxy".into()),
                usage: None,
            }))
        })
    }
}

#[tokio::test]
async fn subscription_import_falls_back_to_local_proxy_when_kernel_running() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let fetcher = Arc::new(ProxyFallbackFetcher {
        observed_use_proxy: Mutex::new(Vec::new()),
    });

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://sub-proxy-fallback",
        )),
        Arc::new(TestKernel::default()),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();

    let imported = handle
        .bus()
        .import_remote_profile("https://blocked.example.com/sub.yaml", None)
        .await
        .expect("import must succeed via local proxy fallback");
    assert_eq!(imported.name, "ViaProxy");
    assert_eq!(
        *fetcher.observed_use_proxy.lock().unwrap(),
        vec![(false, 7897), (true, 7897)]
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn reload_rollback_disables_sysproxy_and_marks_stopped_when_service_restart_recovery_fails() {
    let dir = tempfile::tempdir().unwrap();
    let bin = create_dummy_bin(dir.path());
    let staged_root = dir.path().join("service-private-runtime");
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    *ipc.stage_dir.lock().unwrap() = Some(staged_root);
    let kernel = Arc::new(TestKernel::default());
    let sysproxy_backend = InMemorySystemProxyBackend::default();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();
    let runtime_dir = cfg_mgr.runtime_dir();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://reload-double-fail",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(sysproxy_backend.snapshot().enable);

    let working_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();

    // Fail staged hot-reload AND fail both restart_remote and start_remote so recovery fails too.
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    ipc.fail_restart.store(true, Ordering::SeqCst);
    ipc.fail_start.store(true, Ordering::SeqCst);

    let err = handle
        .bus()
        .update_network_settings(19333, false, false, vec![])
        .await
        .expect_err("failed staged reload + restart must return error");
    assert!(matches!(err, CoreError::Kernel(_)));

    // `active.yaml` must be restored to last_known_good, OS sysproxy MUST be disabled (no blackhole),
    // and RuntimeSlice must reflect kernel_running == false!
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        working_yaml
    );
    let snap = handle.snapshot();
    assert!(
        !snap.runtime.kernel_running,
        "dead kernel after failed reload/restart recovery must not remain kernel_running = true"
    );
    assert!(
        !snap.runtime.system_proxy_enabled && !sysproxy_backend.snapshot().enable,
        "OS System Proxy must be disabled immediately when reload rollback recovery fails"
    );
    assert!(snap.proxies.groups.is_empty());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_to_direct_mode_switch_guards_unprivileged_tun_and_rolls_back_to_service_on_failure()
 {
    let dir = tempfile::tempdir().unwrap();
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    let kernel = Arc::new(TestKernel::default());
    let sysproxy_backend = InMemorySystemProxyBackend::default();

    // Non-executable binary file that Service mock accepts, while Direct `Command::spawn` fails on it!
    let unlaunchable_bin = dir.path().join("not-an-executable.bin");
    std::fs::write(&unlaunchable_bin, b"not-a-valid-pe-or-elf").unwrap();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://svc-to-direct-rb",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(unlaunchable_bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_tun_enabled(true).await.unwrap();
    assert!(handle.snapshot().runtime.tun_enabled);

    // 1. Switching Service -> Direct with an unlaunchable binary fails Direct spawn, rolls back
    //    `service_mode_enabled = true` AND `tun_enabled = true`, and restarts the Service kernel!
    let err = handle
        .bus()
        .set_service_mode(false)
        .await
        .expect_err("Service -> Direct with invalid Direct binary must fail and roll back");
    assert!(matches!(err, CoreError::Kernel(_)));

    let after_rb = handle.snapshot();
    assert!(
        after_rb.settings.local.service_mode_enabled,
        "Service -> Direct failure must keep service_mode_enabled = true"
    );
    assert!(
        after_rb.runtime.kernel_running,
        "Service -> Direct rollback must restart the working Service kernel"
    );
    assert!(
        after_rb.settings.syncable.tun_enabled && after_rb.runtime.tun_enabled,
        "Service -> Direct rollback must preserve TUN enabled state"
    );

    // 2. With a launchable Direct script, Service -> Direct succeeds and disables unprivileged
    //    Windows TUN automatically instead of trapping Direct Mihomo on Wintun!
    #[cfg(windows)]
    let script_path = {
        let p = dir.path().join("stay-alive-direct.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").unwrap();
        p
    };
    #[cfg(unix)]
    let script_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("stay-alive-direct.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    handle
        .bus()
        .set_mihomo_binary_path(Some(script_path))
        .await
        .unwrap();
    handle
        .bus()
        .set_service_mode(false)
        .await
        .expect("Service -> Direct must succeed with launchable binary");

    let after_direct = handle.snapshot();
    assert!(!after_direct.settings.local.service_mode_enabled);
    assert!(after_direct.runtime.kernel_running);
    if cfg!(windows) && !verve_sys::is_process_elevated() {
        assert!(
            !after_direct.settings.syncable.tun_enabled && !after_direct.runtime.tun_enabled,
            "switching Service -> unprivileged Direct on Windows must disable TUN cleanly"
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_supervisor_switch_double_failure_restores_prechange_backup_and_disables_sysproxy() {
    let dir = tempfile::tempdir().unwrap();
    let ipc = Arc::new(ConfigurableServiceIpc::default());
    // Service probes Available (so Direct -> Service TUN promotion triggers), but start_remote fails!
    ipc.fail_start.store(true, Ordering::SeqCst);
    let kernel = Arc::new(TestKernel::default());
    let sysproxy_backend = InMemorySystemProxyBackend::default();

    #[cfg(windows)]
    let script_path = {
        let p = dir.path().join("direct-ephemeral.cmd");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").unwrap();
        p
    };
    #[cfg(unix)]
    let script_path = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("direct-ephemeral.sh");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let runtime_dir = cfg_mgr.runtime_dir();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(script_path.clone()),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile("p1", "P1", "rules:\n  - MATCH,DIRECT\n", None)
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(sysproxy_backend.snapshot().enable);

    let pre_tun_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    let pre_tun_doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&pre_tun_yaml).unwrap();
    assert_ne!(
        pre_tun_doc
            .get("tun")
            .and_then(|t| t.get("enable"))
            .and_then(|v| v.as_bool()),
        Some(true),
        "pre-TUN active.yaml must not have tun.enable: true"
    );

    // Switch custom binary path to an unlaunchable file (kept on disk so auto-discovery does NOT
    // fall back to any system Mihomo) BEFORE calling set_tun_enabled(true), so BOTH Service
    // `start_remote` AND Direct rollback `Command::spawn` fail deterministically!
    if cfg!(windows) && !verve_sys::is_process_elevated() {
        let bad_bin = dir.path().join("broken-rollback.bin");
        std::fs::write(&bad_bin, b"not-a-valid-executable").unwrap();
        handle
            .bus()
            .set_mihomo_binary_path(Some(bad_bin))
            .await
            .unwrap();
        let err = handle
            .bus()
            .set_tun_enabled(true)
            .await
            .expect_err("double-failure TUN switch must return error");
        assert!(matches!(err, CoreError::Kernel(_)));

        let snap = handle.snapshot();
        assert!(!snap.runtime.kernel_running);
        assert!(
            !snap.runtime.system_proxy_enabled && !sysproxy_backend.snapshot().enable,
            "OS System Proxy must be disabled on TUN supervisor-switch double failure"
        );
        assert!(!snap.settings.syncable.tun_enabled);
        assert!(!snap.settings.local.service_mode_enabled);
        assert_eq!(
            std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
            pre_tun_yaml,
            "last_known_good.yaml must preserve pre-change config (not be clobbered by double-commit)"
        );
    }

    handle.shutdown().await.unwrap();
}
