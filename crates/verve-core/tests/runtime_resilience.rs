//! Headless integration tests for kernel runtime resilience:
//! - automatic crash restart with bounded backoff (sysproxy restored while down, re-applied after)
//! - settings changes applied through `PATCH /configs` with reload fallback
//! - System Proxy Guard contention backoff and user resume
//! - privileged service maintenance guard (install/repair without a crash storm)
//! - first-start geo database download from a local mirror

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use verve_compiler::CompilerPipeline;
use verve_config::ConfigManager;
use verve_core::{
    AppCoordinator, AppSnapshot, CoordinatorConfig, CoordinatorHandle, CoreError, GeoDataState,
    KernelRecoveryState, ServiceControlAction, ServiceControlBackend,
};
use verve_kernel::{
    ConfigDiagnostic, DaemonIpcSupervisor, KernelCapabilities, KernelError, KernelSupervisor,
    ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyNode, ProxyTopology,
    RemoteKernelStatus, RemoteServiceInfo, RuleSnapshot, ServiceIpcClient, StagedRuntimePaths,
    TelemetryKind, TelemetryStream,
};
use verve_protocol::{PROTOCOL_VERSION, default_feature_flags};
use verve_sys::{InMemorySystemProxyBackend, SystemProxySnapshot};

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct KernelState {
    reloads: AtomicUsize,
    patches: Mutex<Vec<serde_json::Value>>,
    fail_patch: AtomicBool,
    reject_next_config: AtomicBool,
    /// The fake service whose "kernel" answers the control plane only while it runs.
    service: Mutex<Option<Arc<FakeService>>>,
}

#[derive(Clone, Default)]
struct TestKernel {
    state: Arc<KernelState>,
}

impl ProxyKernel for TestKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        let service = self.state.service.lock().unwrap().clone();
        if service.is_some_and(|s| !s.running.load(Ordering::SeqCst)) {
            return Err(KernelError::Timeout);
        }
        Ok(Some("Mihomo Meta v1.19.2".into()))
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        if self.state.reject_next_config.swap(false, Ordering::SeqCst) {
            return Err(vec![ConfigDiagnostic {
                line: None,
                column: None,
                message: "configuration rejected by test kernel".into(),
            }]);
        }
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        self.state.reloads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn patch_config(&self, patch: &serde_json::Value) -> Result<(), KernelError> {
        if self.state.fail_patch.load(Ordering::SeqCst) {
            return Err(KernelError::Protocol("simulated PATCH failure".into()));
        }
        self.state.patches.lock().unwrap().push(patch.clone());
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "node-a".into(),
            ProxyNode {
                name: "node-a".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: None,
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
                now: Some("node-a".into()),
                fixed: None,
                all: vec!["node-a".into()],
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
        Ok(10)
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

/// Fake privileged service: the "kernel" is just a running flag plus a PID counter.
struct FakeService {
    running: AtomicBool,
    available: AtomicBool,
    fail_start: AtomicBool,
    fail_stop: AtomicBool,
    pid: AtomicU32,
    starts: AtomicUsize,
    last_exit_reason: Mutex<Option<String>>,
}

impl Default for FakeService {
    fn default() -> Self {
        Self {
            running: AtomicBool::new(false),
            available: AtomicBool::new(true),
            fail_start: AtomicBool::new(false),
            fail_stop: AtomicBool::new(false),
            pid: AtomicU32::new(9000),
            starts: AtomicUsize::new(0),
            last_exit_reason: Mutex::new(None),
        }
    }
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = Result<T, KernelError>> + Send + 'a>>;

impl ServiceIpcClient for FakeService {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> BoxFut<'a, u32> {
        Box::pin(async move {
            if !self.available.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceUnavailable);
            }
            if self.fail_start.load(Ordering::SeqCst) {
                return Err(KernelError::Protocol("SpawnFailed: simulated".into()));
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.running.store(true, Ordering::SeqCst);
            *self.last_exit_reason.lock().unwrap() = None;
            Ok(self.pid.fetch_add(1, Ordering::SeqCst) + 1)
        })
    }

    fn stop_remote<'a>(&'a self) -> BoxFut<'a, ()> {
        Box::pin(async move {
            if self.fail_stop.load(Ordering::SeqCst) {
                return Err(KernelError::Protocol("simulated stop failure".into()));
            }
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn query_remote_status<'a>(&'a self) -> BoxFut<'a, RemoteKernelStatus> {
        Box::pin(async move {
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

    fn read_remote_stderr_tail<'a>(&'a self, _max_lines: usize) -> BoxFut<'a, Vec<String>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn stage_runtime<'a>(
        &'a self,
        _config_path: &'a Path,
        _work_dir: &'a Path,
    ) -> BoxFut<'a, Option<StagedRuntimePaths>> {
        Box::pin(async move { Ok(None) })
    }

    fn restart_remote<'a>(&'a self, _config_path: Option<&'a Path>) -> BoxFut<'a, u32> {
        Box::pin(async move {
            self.running.store(true, Ordering::SeqCst);
            Ok(self.pid.fetch_add(1, Ordering::SeqCst) + 1)
        })
    }

    fn query_remote_service_info<'a>(&'a self) -> BoxFut<'a, RemoteServiceInfo> {
        Box::pin(async move {
            let status = self.query_remote_status().await?;
            Ok(RemoteServiceInfo {
                status,
                protocol_version: Some(PROTOCOL_VERSION),
                service_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                supports_stage_runtime: false,
                supports_graceful_stop: true,
                feature_flags: default_feature_flags(),
                last_exit_reason: self.last_exit_reason.lock().unwrap().clone(),
                restart_count: 0,
                staged_config_path: None,
                policy: None,
            })
        })
    }
}

/// Service installer that stops the service (and its kernel) for a while, like a repair does.
struct RepairingInstaller {
    service: Arc<FakeService>,
    sysproxy: InMemorySystemProxyBackend,
    downtime: Duration,
    sysproxy_kept_during_install: Arc<AtomicBool>,
}

impl ServiceControlBackend for RepairingInstaller {
    fn install_service<'a>(
        &'a self,
        _trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            self.service.running.store(false, Ordering::SeqCst);
            self.service.available.store(false, Ordering::SeqCst);
            tokio::time::sleep(self.downtime).await;
            self.sysproxy_kept_during_install
                .store(self.sysproxy.snapshot().enable, Ordering::SeqCst);
            self.service.available.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move { Ok(()) })
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    runtime_dir: PathBuf,
    handle: CoordinatorHandle<TestKernel>,
    kernel: TestKernel,
    service: Arc<FakeService>,
    sysproxy: InMemorySystemProxyBackend,
}

fn spawn_service_mode(
    profile_yaml: &str,
    customize: impl FnOnce(&mut CoordinatorConfig, &Arc<FakeService>, &InMemorySystemProxyBackend),
) -> (Harness, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("dummy-mihomo.bin");
    std::fs::write(&bin, b"dummy").expect("write dummy bin");
    let service = Arc::new(FakeService::default());
    let kernel = TestKernel::default();
    *kernel.state.service.lock().unwrap() = Some(Arc::clone(&service));
    let sysproxy = InMemorySystemProxyBackend::new(SystemProxySnapshot::default());

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().expect("load local");
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).expect("save local");
    let runtime_dir = cfg_mgr.runtime_dir();

    let mut config = CoordinatorConfig {
        kernel_binary_path: Some(bin),
        kernel_watchdog_interval: Duration::from_millis(20),
        crash_restart_base_delay: Duration::from_millis(40),
        service_ipc_client: Some(Arc::clone(&service) as Arc<dyn ServiceIpcClient>),
        system_proxy_backend: Some(Arc::new(sysproxy.clone())),
        ..Default::default()
    };
    customize(&mut config, &service, &sysproxy);

    let handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&service) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            config.control_endpoint.as_str_lossy(),
        )),
        Arc::new(kernel.clone()),
        config,
    )
    .expect("spawn coordinator");

    (
        Harness {
            _dir: dir,
            runtime_dir,
            handle,
            kernel,
            service,
            sysproxy,
        },
        profile_yaml.to_owned(),
    )
}

impl Harness {
    async fn activate(&self, yaml: &str) {
        self.handle
            .bus()
            .import_local_profile("p1", "P1", yaml, None)
            .await
            .expect("import profile");
        self.handle
            .bus()
            .activate_profile("p1")
            .await
            .expect("activate profile");
    }

    async fn wait_for(&self, what: &str, cond: impl Fn(&AppSnapshot) -> bool) -> Arc<AppSnapshot> {
        let deadline = Instant::now() + WAIT;
        loop {
            let snap = self.handle.snapshot();
            if cond(&snap) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: runtime = {:?}",
                snap.runtime
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

const SIMPLE_PROFILE: &str = "rules:\n  - MATCH,DIRECT\n";

#[tokio::test]
async fn crashed_kernel_restarts_with_backoff_and_gives_up_after_repeated_crashes() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |_, _, _| {});
    h.activate(&yaml).await;
    let first_pid = h.handle.bus().start_kernel().await.expect("start kernel");
    h.handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("sysproxy");
    assert!(h.sysproxy.snapshot().enable);

    // Crash #1: the OS proxy is restored while the kernel is down, a restart is scheduled.
    h.service.running.store(false, Ordering::SeqCst);
    let down = h
        .wait_for("kernel loss with a scheduled restart", |s| {
            !s.runtime.kernel_running
                && !matches!(s.runtime.kernel_recovery, KernelRecoveryState::Idle)
        })
        .await;
    assert!(
        matches!(
            down.runtime.kernel_recovery,
            KernelRecoveryState::Restarting { attempt: 1, .. }
        ),
        "{:?}",
        down.runtime.kernel_recovery
    );
    assert!(
        !h.sysproxy.snapshot().enable,
        "OS proxy restored while down"
    );
    assert!(down.settings.syncable.system_proxy_enabled, "intent kept");

    // The automatic restart brings the kernel and the system proxy back.
    let back = h
        .wait_for("automatic restart with system proxy re-applied", |s| {
            s.runtime.kernel_running && s.runtime.system_proxy_enabled
        })
        .await;
    assert_ne!(back.runtime.kernel_pid, Some(first_pid));
    assert_eq!(back.runtime.kernel_recovery, KernelRecoveryState::Idle);
    assert!(h.sysproxy.snapshot().enable, "system proxy re-applied");

    // Crash again while restarts keep failing: give up after more than three crashes.
    h.service.fail_start.store(true, Ordering::SeqCst);
    h.service.running.store(false, Ordering::SeqCst);
    let gave_up = h
        .wait_for("give up", |s| {
            matches!(
                s.runtime.kernel_recovery,
                KernelRecoveryState::GaveUp { .. }
            )
        })
        .await;
    assert!(!gave_up.runtime.kernel_running);
    assert!(
        gave_up
            .runtime
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("automatic restart stopped")),
        "{:?}",
        gave_up.runtime.last_error
    );
    assert!(!h.sysproxy.snapshot().enable);
    let starts_after_give_up = h.service.starts.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !h.handle.snapshot().runtime.kernel_running,
        "no more retries"
    );

    // A manual start resets the crash budget.
    h.service.fail_start.store(false, Ordering::SeqCst);
    h.handle.bus().start_kernel().await.expect("manual start");
    let snap = h.handle.snapshot();
    assert!(snap.runtime.kernel_running);
    assert_eq!(snap.runtime.kernel_recovery, KernelRecoveryState::Idle);
    assert_eq!(
        h.service.starts.load(Ordering::SeqCst),
        starts_after_give_up + 1
    );

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn manual_stop_cancels_a_pending_crash_restart() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |config, _, _| {
        config.crash_restart_base_delay = Duration::from_millis(500);
    });
    h.activate(&yaml).await;
    h.handle.bus().start_kernel().await.expect("start kernel");
    h.service.running.store(false, Ordering::SeqCst);
    h.wait_for("restart scheduled", |s| {
        matches!(
            s.runtime.kernel_recovery,
            KernelRecoveryState::Restarting { .. }
        )
    })
    .await;

    h.handle.bus().stop_kernel().await.expect("stop");
    let starts = h.service.starts.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let snap = h.handle.snapshot();
    assert!(!snap.runtime.kernel_running);
    assert_eq!(snap.runtime.kernel_recovery, KernelRecoveryState::Idle);
    assert_eq!(h.service.starts.load(Ordering::SeqCst), starts);

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn settings_changes_patch_in_place_and_fall_back_to_reload() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |_, _, _| {});
    h.activate(&yaml).await;
    h.handle.bus().start_kernel().await.expect("start kernel");
    let reloads = || h.kernel.state.reloads.load(Ordering::SeqCst);
    let base_reloads = reloads();

    // Port + LAN change: PATCH only, no reload.
    h.handle
        .bus()
        .update_network_settings(17_999, true, false, Vec::new())
        .await
        .expect("network settings");
    {
        let patches = h.kernel.state.patches.lock().unwrap();
        let last = patches.last().expect("a PATCH was sent");
        assert_eq!(last["mixed-port"], 17_999);
        assert_eq!(last["allow-lan"], true);
    }
    assert_eq!(reloads(), base_reloads, "patchable change must not reload");
    let active = std::fs::read_to_string(h.runtime_dir.join("active.yaml")).unwrap();
    assert!(active.contains("17999"), "active.yaml stays committed");

    // Log level change: PATCH.
    let settings = h.handle.snapshot().settings.syncable.clone();
    h.handle
        .bus()
        .update_kernel_settings(
            "debug",
            settings.unified_delay,
            settings.auto_close_connections,
            settings.default_delay_test_url.clone(),
            settings.default_delay_test_timeout_ms,
        )
        .await
        .expect("kernel settings");
    assert_eq!(
        h.kernel.state.patches.lock().unwrap().last().unwrap()["log-level"],
        "debug"
    );
    assert_eq!(reloads(), base_reloads);

    // A failing PATCH falls back to the transactional reload.
    h.kernel.state.fail_patch.store(true, Ordering::SeqCst);
    h.handle
        .bus()
        .update_network_settings(17_998, true, false, Vec::new())
        .await
        .expect("network settings with fallback");
    assert_eq!(reloads(), base_reloads + 1);
    h.kernel.state.fail_patch.store(false, Ordering::SeqCst);

    // DNS is not patchable: full reload.
    let mut dns = h.handle.snapshot().settings.syncable.dns.clone();
    dns.enabled = !dns.enabled;
    h.handle.bus().update_dns_settings(dns).await.expect("dns");
    assert_eq!(reloads(), base_reloads + 2);

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn rejected_dns_candidate_cannot_leak_into_a_later_network_update() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |_, _, _| {});
    h.activate(&yaml).await;
    let bus = h.handle.bus();
    bus.start_kernel().await.expect("start kernel");

    let settings = h._dir.path().join("settings.toml");
    let active = h.runtime_dir.join("active.yaml");
    let previous_settings = std::fs::read(&settings).unwrap();
    let previous_active = std::fs::read(&active).unwrap();
    let before = h.handle.snapshot().settings.syncable.clone();
    let mut dns = before.dns.clone();
    dns.enabled = !dns.enabled;
    h.kernel
        .state
        .reject_next_config
        .store(true, Ordering::SeqCst);
    assert!(matches!(
        bus.update_dns_settings(dns).await,
        Err(CoreError::Compile(_))
    ));
    assert_eq!(std::fs::read(&settings).unwrap(), previous_settings);
    assert_eq!(std::fs::read(&active).unwrap(), previous_active);
    assert_eq!(
        h.handle.snapshot().settings.syncable.dns.enabled,
        before.dns.enabled
    );

    // A later successful write exercises the coordinator's private copy of the settings.
    bus.set_tcp_concurrent(!before.tcp_concurrent)
        .await
        .unwrap();
    let saved = ConfigManager::open(h._dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert_ne!(saved.tcp_concurrent, before.tcp_concurrent);
    assert_eq!(saved.dns.enabled, before.dns.enabled);
    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sysproxy_guard_pauses_under_contention_and_resumes_on_toggle() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |config, _, _| {
        config.sysproxy_guard_interval_override = Some(Duration::from_millis(20));
    });
    h.activate(&yaml).await;
    h.handle.bus().start_kernel().await.expect("start kernel");
    h.handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("sysproxy");

    let foreign = SystemProxySnapshot {
        enable: true,
        host: "127.0.0.1".into(),
        port: 10_809,
        bypass: String::new(),
    };
    use verve_sys::SystemProxyBackend as _;
    let mut changes = 0;
    while changes < 10 {
        h.sysproxy.apply(&foreign).unwrap();
        changes += 1;
        let deadline = Instant::now() + WAIT;
        loop {
            if h.handle.snapshot().runtime.sysproxy_guard_paused {
                break;
            }
            if h.sysproxy.snapshot().port != foreign.port {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "guard neither re-applied nor paused"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if h.handle.snapshot().runtime.sysproxy_guard_paused {
            break;
        }
    }
    assert_eq!(
        changes, 6,
        "guard pauses on the sixth change within a minute"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        h.sysproxy.snapshot(),
        foreign,
        "a paused guard leaves the other application's proxy alone"
    );
    assert!(h.handle.snapshot().settings.syncable.system_proxy_enabled);

    // Toggling System Proxy is the explicit decision that resumes the guard.
    h.handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("re-take");
    let snap = h.handle.snapshot();
    assert!(!snap.runtime.sysproxy_guard_paused);
    assert!(snap.runtime.system_proxy_enabled);
    assert_ne!(h.sysproxy.snapshot().port, foreign.port);

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn service_repair_is_not_a_crash_and_restarts_the_kernel() {
    let kept = Arc::new(AtomicBool::new(false));
    let kept_for_backend = Arc::clone(&kept);
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, move |config, service, sysproxy| {
        config.service_control_backend = Some(Arc::new(RepairingInstaller {
            service: Arc::clone(service),
            sysproxy: sysproxy.clone(),
            downtime: Duration::from_millis(300),
            sysproxy_kept_during_install: kept_for_backend,
        }));
    });
    h.activate(&yaml).await;
    let first_pid = h.handle.bus().start_kernel().await.expect("start kernel");
    h.handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("sysproxy");

    tokio::time::timeout(
        WAIT,
        h.handle.bus().service_action(ServiceControlAction::Install),
    )
    .await
    .expect("install finishes")
    .expect("install succeeds");

    assert!(
        kept.load(Ordering::SeqCst),
        "the OS proxy must not be torn down while the service is being repaired"
    );
    let snap = h.handle.snapshot();
    assert!(snap.runtime.kernel_running, "kernel restarted after repair");
    assert_ne!(snap.runtime.kernel_pid, Some(first_pid));
    assert_eq!(snap.runtime.kernel_recovery, KernelRecoveryState::Idle);
    assert!(
        snap.runtime.last_error.is_none(),
        "{:?}",
        snap.runtime.last_error
    );
    assert!(h.sysproxy.snapshot().enable);

    h.handle.shutdown().await.expect("shutdown");
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn serve_routes(routes: HashMap<String, Vec<u8>>) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    let routes = Arc::new(routes);
    let task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req);
                let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, body) = match routes.get(&path) {
                    Some(body) => ("200 OK", body.clone()),
                    None => ("404 Not Found", Vec::new()),
                };
                let mut resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                resp.extend_from_slice(&body);
                let _ = sock.write_all(&resp).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/geo"), task)
}

#[tokio::test]
async fn running_subscription_keeps_its_grant_and_runtime_together_on_validation_failure() {
    let source =
        b"proxies: [{name: TestNode, type: direct}]\nlisteners: [{name: device-only, type: http, port: 18001}]\nrules: ['MATCH,DIRECT']\n";
    let (base, server) =
        serve_routes(HashMap::from([("/geo/sub.yaml".into(), source.to_vec())])).await;
    let (mut h, _) = spawn_service_mode(SIMPLE_PROFILE, |_, _, _| {});
    let bus = h.handle.bus();
    let profile = bus
        .import_remote_profile(format!("{base}/sub.yaml"), Some("Device".into()))
        .await
        .unwrap();
    server.abort();
    bus.activate_profile(&profile.id).await.unwrap();
    bus.start_kernel().await.unwrap();
    let active = || std::fs::read_to_string(h.runtime_dir.join("active.yaml")).unwrap();
    let review = bus
        .review_inbounds(profile.id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(!review.allowed);
    assert!(!active().contains("device-only"));
    for allow in [true, false] {
        let before = bus
            .review_inbounds(profile.id.clone())
            .await
            .unwrap()
            .unwrap();
        let old = active();
        h.kernel
            .state
            .reject_next_config
            .store(true, Ordering::SeqCst);
        assert!(matches!(
            bus.set_inbound_grant(before.clone(), allow).await,
            Err(CoreError::Compile(_))
        ));
        assert_eq!(active(), old);
        assert_eq!(
            bus.review_inbounds(profile.id.clone())
                .await
                .unwrap()
                .unwrap(),
            before
        );
        let after = bus.set_inbound_grant(before, allow).await.unwrap();
        assert_eq!(after.allowed, allow);
        assert_eq!(active().contains("device-only"), allow);
    }
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_geo_databases_are_downloaded_before_the_first_start() {
    let geosite = b"\x0a\x04\x0a\x02cn".to_vec();
    let mut mmdb = vec![7_u8; 32];
    mmdb.extend_from_slice(b"\xAB\xCD\xEFMaxMind.com");
    let mut routes = HashMap::new();
    routes.insert(
        "/geo/geosite.dat.sha256sum".to_owned(),
        format!("{}  geosite.dat\n", sha256_hex(&geosite)).into_bytes(),
    );
    routes.insert("/geo/geosite.dat".to_owned(), geosite.clone());
    routes.insert(
        "/geo/geoip.metadb.sha256sum".to_owned(),
        format!("{}  geoip.metadb\n", sha256_hex(&mmdb)).into_bytes(),
    );
    routes.insert("/geo/geoip.metadb".to_owned(), mmdb.clone());
    let (source, server) = serve_routes(routes).await;

    let profile = "rules:\n  - GEOSITE,cn,DIRECT\n  - GEOIP,cn,DIRECT\n  - MATCH,DIRECT\n";
    let (mut h, yaml) = spawn_service_mode(profile, move |config, _, _| {
        config.geo_data_sources = vec![source];
    });
    h.activate(&yaml).await;

    tokio::time::timeout(WAIT, h.handle.bus().start_kernel())
        .await
        .expect("start finishes")
        .expect("start succeeds after geo download");

    assert_eq!(
        std::fs::read(h.runtime_dir.join("GeoSite.dat")).unwrap(),
        geosite
    );
    assert_eq!(
        std::fs::read(h.runtime_dir.join("Country.mmdb")).unwrap(),
        mmdb
    );
    let snap = h.handle.snapshot();
    assert!(snap.runtime.kernel_running);
    assert_eq!(snap.runtime.geo_data, GeoDataState::Idle);

    h.handle.shutdown().await.expect("shutdown");
    server.abort();
}

#[tokio::test]
async fn failed_geo_download_is_surfaced_but_does_not_block_the_start() {
    let (source, server) = serve_routes(HashMap::new()).await;
    let profile = "rules:\n  - GEOSITE,cn,DIRECT\n  - MATCH,DIRECT\n";
    let (mut h, yaml) = spawn_service_mode(profile, move |config, _, _| {
        config.geo_data_sources = vec![source];
    });
    h.activate(&yaml).await;

    let mut dirty = h.handle.snapshots().subscribe();
    let watcher = tokio::spawn({
        let snapshots = Arc::clone(h.handle.snapshots());
        async move {
            let mut saw_failure = false;
            while let Ok(_event) = dirty.recv().await {
                if matches!(
                    snapshots.snapshot().runtime.geo_data,
                    GeoDataState::Failed { .. }
                ) {
                    saw_failure = true;
                    break;
                }
            }
            saw_failure
        }
    });

    tokio::time::timeout(WAIT, h.handle.bus().start_kernel())
        .await
        .expect("start finishes")
        .expect("the kernel still starts (it can fetch geo data itself)");
    assert!(
        tokio::time::timeout(WAIT, watcher)
            .await
            .expect("watcher")
            .expect("join"),
        "the geo download failure must be published"
    );
    assert!(!h.runtime_dir.join("GeoSite.dat").exists());

    h.handle.shutdown().await.expect("shutdown");
    server.abort();
}

#[tokio::test]
async fn bundled_geo_databases_seed_offline_without_network_download() {
    let bundled = tempfile::tempdir().expect("bundled geodata dir");
    let geosite = b"\x0a\x04\x0a\x02cn".to_vec();
    let mut mmdb = vec![9_u8; 32];
    mmdb.extend_from_slice(b"\xAB\xCD\xEFMaxMind.com");
    std::fs::write(bundled.path().join("GeoSite.dat"), &geosite).unwrap();
    std::fs::write(bundled.path().join("Country.mmdb"), &mmdb).unwrap();

    // Point the online downloader at an empty 404 server to prove no network fetch is attempted
    // once bundled geodata is seeded.
    let (source, server) = serve_routes(HashMap::new()).await;
    let bundled_path = bundled.path().to_path_buf();
    let profile = "rules:\n  - GEOSITE,cn,DIRECT\n  - GEOIP,cn,DIRECT\n  - MATCH,DIRECT\n";
    let (mut h, yaml) = spawn_service_mode(profile, move |config, _, _| {
        config.geo_data_sources = vec![source];
        config.bundled_geo_data_dir = Some(bundled_path);
    });
    h.activate(&yaml).await;

    tokio::time::timeout(WAIT, h.handle.bus().start_kernel())
        .await
        .expect("start finishes")
        .expect("start succeeds offline using bundled geodata");

    assert_eq!(
        std::fs::read(h.runtime_dir.join("GeoSite.dat")).unwrap(),
        geosite
    );
    assert_eq!(
        std::fs::read(h.runtime_dir.join("Country.mmdb")).unwrap(),
        mmdb
    );
    let snap = h.handle.snapshot();
    assert!(snap.runtime.kernel_running);
    assert_eq!(snap.runtime.geo_data, GeoDataState::Idle);

    // Deleting a runtime geo file and restarting re-seeds it from the bundle without overwriting
    // a user-updated sibling file.
    let user_updated_geosite = b"\x0a\x06\x0a\x04user".to_vec();
    std::fs::write(h.runtime_dir.join("GeoSite.dat"), &user_updated_geosite).unwrap();
    std::fs::remove_file(h.runtime_dir.join("Country.mmdb")).unwrap();

    tokio::time::timeout(WAIT, h.handle.bus().stop_kernel())
        .await
        .expect("stop finishes")
        .expect("stop succeeds");
    tokio::time::timeout(WAIT, h.handle.bus().start_kernel())
        .await
        .expect("restart finishes")
        .expect("restart succeeds offline");

    assert_eq!(
        std::fs::read(h.runtime_dir.join("Country.mmdb")).unwrap(),
        mmdb
    );
    assert_eq!(
        std::fs::read(h.runtime_dir.join("GeoSite.dat")).unwrap(),
        user_updated_geosite
    );
    assert_eq!(h.handle.snapshot().runtime.geo_data, GeoDataState::Idle);

    h.handle.shutdown().await.expect("shutdown");
    server.abort();
}

#[tokio::test]
async fn service_install_after_unavailable_boot_auto_starts_kernel_and_clears_error() {
    let kept = Arc::new(AtomicBool::new(false));
    let kept_for_backend = Arc::clone(&kept);
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, move |config, service, sysproxy| {
        service.available.store(false, Ordering::SeqCst);
        config.service_control_backend = Some(Arc::new(RepairingInstaller {
            service: Arc::clone(service),
            sysproxy: sysproxy.clone(),
            downtime: Duration::from_millis(50),
            sysproxy_kept_during_install: kept_for_backend,
        }));
    });
    h.activate(&yaml).await;

    // 1. Initial start fails because verve-service is unreachable.
    let err = h
        .handle
        .bus()
        .start_kernel()
        .await
        .expect_err("start must fail while service is unavailable");
    assert!(matches!(err, CoreError::Kernel(_)));
    let failed_snap = h.handle.snapshot();
    assert!(!failed_snap.runtime.kernel_running);
    assert!(failed_snap.runtime.last_error.is_some());
    assert!(matches!(
        failed_snap.runtime.service_status,
        verve_core::ServiceStatus::Unavailable { .. }
    ));

    // 2. Installing/repairing the service brings it online, clears the stale error, and
    //    automatically starts the kernel for the active profile.
    tokio::time::timeout(
        WAIT,
        h.handle.bus().service_action(ServiceControlAction::Install),
    )
    .await
    .expect("install finishes")
    .expect("install succeeds");

    let snap = h.handle.snapshot();
    assert!(
        snap.runtime.kernel_running,
        "kernel must auto-start after service repair succeeds following a failed start"
    );
    assert!(
        snap.runtime.last_error.is_none(),
        "stale startup error must be cleared after service recovery: {:?}",
        snap.runtime.last_error
    );
    assert!(matches!(
        snap.runtime.service_status,
        verve_core::ServiceStatus::Available {
            running_pid: Some(_)
        }
    ));

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn bootstrap_service_probe_preserves_running_pid_and_clears_stale_exit_reason() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |_config, service, _sysproxy| {
        *service.last_exit_reason.lock().unwrap() = Some("stopped by client request".into());
    });
    h.activate(&yaml).await;

    tokio::time::timeout(WAIT, h.handle.bus().bootstrap_runtime())
        .await
        .expect("bootstrap finishes")
        .expect("bootstrap succeeds");

    // Allow the background post-bootstrap ServiceProbe task to deliver its InternalEvent.
    let deadline = Instant::now() + WAIT;
    loop {
        let snap = h.handle.snapshot();
        if snap.runtime.service_version.is_some() {
            assert!(snap.runtime.kernel_running);
            assert!(matches!(
                snap.runtime.service_status,
                verve_core::ServiceStatus::Available {
                    running_pid: Some(_)
                }
            ));
            assert!(
                snap.runtime.service_last_exit_reason.is_none(),
                "running kernel must not show stale pre-start exit reason: {:?}",
                snap.runtime.service_last_exit_reason
            );
            break;
        }
        assert!(Instant::now() < deadline, "service probe did not complete");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn service_install_returns_error_when_service_never_becomes_ready() {
    struct NoopInstaller;
    impl ServiceControlBackend for NoopInstaller {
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

    let (mut h, _yaml) = spawn_service_mode(SIMPLE_PROFILE, |config, service, _sysproxy| {
        service.available.store(false, Ordering::SeqCst);
        config.service_control_backend = Some(Arc::new(NoopInstaller));
    });

    // Install backend succeeds while IPC remains unavailable; Install must NOT
    // report a false-positive Ok when readiness polling ends Unavailable.
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        h.handle
            .bus()
            .service_action(verve_core::ServiceControlAction::Install),
    )
    .await
    .expect("install action finishes")
    .expect_err("install must fail when service stays unavailable after readiness poll");
    assert!(
        matches!(err, CoreError::ServiceUnavailable { .. }),
        "expected ServiceUnavailable error, got: {err:?}"
    );

    let snap = h.handle.snapshot();
    assert!(matches!(
        snap.runtime.service_status,
        verve_core::ServiceStatus::Unavailable { .. }
    ));
    assert!(snap.runtime.kernel_fault.is_some());

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stop_kernel_clears_stale_faults_and_window_geometry_persists_via_coordinator() {
    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |_config, _service, _sysproxy| {});
    h.activate(&yaml).await;

    // Persist window geometry via the single-writer CQRS command and verify both snapshot & disk.
    h.handle
        .bus()
        .set_window_geometry(1440, 900)
        .await
        .expect("set_window_geometry succeeds");
    let snap = h.handle.snapshot();
    assert_eq!(snap.settings.local.window_width, Some(1440));
    assert_eq!(snap.settings.local.window_height, Some(900));

    let mgr = ConfigManager::open(h._dir.path()).expect("open config manager");
    let reloaded = mgr.load_local().expect("load local.toml");
    assert_eq!(reloaded.window_width, Some(1440));
    assert_eq!(reloaded.window_height, Some(900));

    // Trigger a kernel fault while stopped (e.g., unavailable service during start), then stop
    // cleanly and verify stale faults are cleared.
    h.service.available.store(false, Ordering::SeqCst);
    let _ = h.handle.bus().start_kernel().await;
    assert!(h.handle.snapshot().runtime.last_error.is_some());

    h.service.available.store(true, Ordering::SeqCst);
    h.handle.bus().stop_kernel().await.expect("stop_kernel");
    let after_stop = h.handle.snapshot();
    assert!(after_stop.runtime.kernel_fault.is_none());
    assert!(after_stop.runtime.tun_fault.is_none());
    assert!(after_stop.runtime.sysproxy_fault.is_none());
    assert!(after_stop.runtime.last_error.is_none());

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn failed_service_uninstall_preserves_service_mode_and_clears_busy_state() {
    struct FailingUninstaller;
    impl ServiceControlBackend for FailingUninstaller {
        fn install_service<'a>(
            &'a self,
            _trusted_dirs: &'a [PathBuf],
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }

        fn uninstall_service<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            Box::pin(async { Err(CoreError::InvalidInput("UAC cancelled by user".into())) })
        }
    }

    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |config, _service, _sysproxy| {
        config.service_control_backend = Some(Arc::new(FailingUninstaller));
    });
    h.activate(&yaml).await;
    h.handle.bus().start_kernel().await.expect("start_kernel");
    assert!(h.handle.snapshot().settings.local.service_mode_enabled);

    let err = h
        .handle
        .bus()
        .service_action(ServiceControlAction::Uninstall)
        .await
        .expect_err("failed uninstall must propagate error");
    assert!(err.to_string().contains("UAC cancelled"));

    let snap = h.handle.snapshot();
    assert!(
        snap.settings.local.service_mode_enabled,
        "failed uninstall must preserve service_mode_enabled = true"
    );
    assert!(
        snap.runtime.service_busy.is_none(),
        "service_busy must clear after uninstall completes"
    );
    assert!(
        snap.runtime.kernel_running,
        "kernel must resume in Service Mode after failed uninstall"
    );

    h.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn overlapping_service_install_is_rejected_while_busy() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gate_clone = Arc::clone(&gate);

    struct GatedInstaller {
        gate: Arc<tokio::sync::Notify>,
    }
    impl ServiceControlBackend for GatedInstaller {
        fn install_service<'a>(
            &'a self,
            _trusted_dirs: &'a [PathBuf],
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            Box::pin(async move {
                self.gate.notified().await;
                Ok(())
            })
        }

        fn uninstall_service<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    let (mut h, _yaml) = spawn_service_mode(SIMPLE_PROFILE, move |config, _service, _sysproxy| {
        config.service_control_backend = Some(Arc::new(GatedInstaller { gate: gate_clone }));
    });

    let bus1 = h.handle.bus().clone();
    let first =
        tokio::spawn(async move { bus1.service_action(ServiceControlAction::Install).await });

    // Wait until the first install marks service_busy = Some(Installing).
    let deadline = Instant::now() + WAIT;
    loop {
        if h.handle.snapshot().runtime.service_busy
            == Some(verve_core::ServiceBusyAction::Installing)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "service_busy did not enter Installing"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let second_err = h
        .handle
        .bus()
        .service_action(ServiceControlAction::Install)
        .await
        .expect_err("overlapping service install must be rejected");
    assert!(matches!(second_err, CoreError::InvalidInput(_)));

    gate.notify_one();
    first
        .await
        .expect("join first install")
        .expect("first install succeeds");
    assert!(h.handle.snapshot().runtime.service_busy.is_none());

    h.handle.shutdown().await.expect("shutdown");
}

fn configure_update(config: &mut CoordinatorConfig) {
    use verve_core::{StaticUpdateChecker, StaticUpdateDownloader, UpdateAsset, UpdateCheckResult};
    let payload = b"MZ-uac-cancel-rollback-installer".to_vec();
    let release = UpdateCheckResult {
        current_version: "0.7.0".into(),
        latest_version: "0.8.0".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.8.0".into(),
        release_notes: Some("notes".into()),
        published_at: None,
        installer_asset: Some(UpdateAsset {
            name: "Verve-0.8.0-windows-x64-setup.exe".into(),
            download_url: "https://github.com/wangdiandao/verve/releases/download/v0.8.0/Verve-0.8.0-windows-x64-setup.exe".into(),
            size_bytes: Some(payload.len() as u64),
            sha256: None,
            checksum_url: None,
        }),
    };

    config.update_checker = Some(Arc::new(StaticUpdateChecker::new(release)));
    config.update_downloader = Some(Arc::new(StaticUpdateDownloader::new(payload)));
}

async fn running_update_fixture(
    portable: bool,
) -> (Harness, Arc<verve_core::RecordingUpdateInstaller>) {
    let installer = Arc::new(verve_core::RecordingUpdateInstaller::default());
    let (h, yaml) = spawn_service_mode(SIMPLE_PROFILE, |config, _, _| {
        configure_update(config);
        config.portable_mode = portable;
        config.update_installer = Some(installer.clone());
    });
    h.activate(&yaml).await;
    h.handle.bus().start_kernel().await.unwrap();
    h.handle.bus().set_system_proxy(true).await.unwrap();
    (h, installer)
}

#[tokio::test]
async fn portable_update_keeps_release_link_without_downloading_or_stopping() {
    let (mut h, installer) = running_update_fixture(true).await;
    let original = h.handle.snapshot().runtime.kernel_pid;
    let bus = h.handle.bus();
    let release = bus.check_for_updates().await.unwrap();
    assert!(release.has_update && release.release_url.ends_with("/v0.8.0"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            &bus.build_diagnostic_preview()
                .await
                .unwrap()
                .system_info_json
        )
        .unwrap()["install_mode"],
        "portable"
    );
    assert!(release.installer_asset.is_none());
    assert_eq!(
        h.handle.snapshot().runtime.update.latest.as_ref(),
        Some(&release)
    );
    assert!(bus.download_update().await.is_err());
    assert!(bus.install_update().await.is_err());
    assert!(installer.launched_paths().is_empty());
    assert_eq!(h.handle.snapshot().runtime.kernel_pid, original);
    assert!(h.sysproxy.snapshot().enable);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn changed_installer_is_rejected_before_kernel_or_system_proxy_handoff() {
    let (mut h, installer) = running_update_fixture(false).await;
    let original = h.handle.snapshot().runtime.kernel_pid;
    let bus = h.handle.bus();
    bus.check_for_updates().await.unwrap();
    let path = bus.download_update().await.unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let error = bus.install_update().await.unwrap_err();
    assert!(error.to_string().contains("SHA-256"));
    assert!(matches!(
        h.handle.snapshot().runtime.update.stage,
        verve_core::UpdateStage::Failed { .. }
    ));
    assert!(installer.launched_paths().is_empty());
    assert_eq!(h.handle.snapshot().runtime.kernel_pid, original);
    assert!(h.sysproxy.snapshot().enable);
    bus.download_update().await.unwrap();
    bus.install_update().await.unwrap();
    assert_eq!(installer.launched_paths(), vec![path]);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_update_installer_does_not_interrupt_running_service() {
    let (mut h, installer) = running_update_fixture(false).await;
    let original = h.handle.snapshot().runtime.kernel_pid;
    let bus = h.handle.bus();
    bus.check_for_updates().await.unwrap();
    let path = bus.download_update().await.unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(bus.install_update().await.is_err());
    assert!(matches!(
        h.handle.snapshot().runtime.update.stage,
        verve_core::UpdateStage::Failed { .. }
    ));
    assert!(installer.launched_paths().is_empty());
    assert_eq!(h.handle.snapshot().runtime.kernel_pid, original);
    assert!(h.sysproxy.snapshot().enable);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_aborts_when_service_refuses_stop_and_readopts_existing_kernel() {
    let (mut h, installer) = running_update_fixture(false).await;
    let original = h.handle.snapshot().runtime.kernel_pid;
    let bus = h.handle.bus();
    bus.check_for_updates().await.unwrap();
    let path = bus.download_update().await.unwrap();
    let active = h.runtime_dir.join("active.yaml");
    let settings = h._dir.path().join("settings.toml");
    let before = std::fs::read(&active).unwrap();
    let saved = std::fs::read(&settings).unwrap();
    h.service.fail_stop.store(true, Ordering::SeqCst);
    let err = bus.install_update().await.unwrap_err();
    h.service.fail_stop.store(false, Ordering::SeqCst);
    assert!(err.to_string().contains("simulated stop failure"));
    assert!(installer.launched_paths().is_empty());
    assert!(path.is_file());
    assert_eq!(std::fs::read(&active).unwrap(), before);
    assert_eq!(std::fs::read(&settings).unwrap(), saved);
    assert_eq!(
        std::fs::read(h._dir.path().join("dummy-mihomo.bin")).unwrap(),
        b"dummy"
    );
    assert_eq!(h.handle.snapshot().runtime.kernel_pid, original);
    assert_eq!(h.service.starts.load(Ordering::SeqCst), 1);
    assert!(h.sysproxy.snapshot().enable && h.handle.snapshot().runtime.system_proxy_enabled);
    assert!(matches!(
        h.handle.snapshot().runtime.update.stage,
        verve_core::UpdateStage::Failed { .. }
    ));
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn update_waits_for_service_maintenance_and_keeps_installer_for_retry() {
    #[derive(Default)]
    struct PausedRepair {
        started: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    impl ServiceControlBackend for PausedRepair {
        fn install_service<'a>(
            &'a self,
            _trusted_dirs: &'a [PathBuf],
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            Box::pin(async move {
                self.started.notify_one();
                self.resume.notified().await;
                Ok(())
            })
        }
        fn uninstall_service<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
            unreachable!()
        }
    }
    let installer = Arc::new(verve_core::RecordingUpdateInstaller::default());
    let repair = Arc::new(PausedRepair::default());
    let (mut h, _) = spawn_service_mode(SIMPLE_PROFILE, |config, _, _| {
        configure_update(config);
        config.update_installer = Some(installer.clone());
        config.service_control_backend = Some(repair.clone());
    });
    let bus = h.handle.bus();
    bus.check_for_updates().await.unwrap();
    let path = bus.download_update().await.unwrap();
    let maintenance = bus.service_action(ServiceControlAction::Install);
    let try_update = async {
        repair.started.notified().await;
        let blocked = bus.install_update().await;
        repair.resume.notify_one();
        assert!(
            blocked
                .unwrap_err()
                .to_string()
                .contains("service maintenance")
        );
        assert!(installer.launched_paths().is_empty());
        assert_eq!(
            h.handle.snapshot().runtime.update.ready_installer_path(),
            Some(path.as_path())
        );
    };
    tokio::time::timeout(WAIT, async { tokio::join!(maintenance, try_update) })
        .await
        .unwrap()
        .0
        .unwrap();
    bus.install_update().await.unwrap();
    assert_eq!(installer.launched_paths(), [path]);
    h.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn install_update_failure_restores_running_kernel_and_system_proxy() {
    use verve_core::{UpdateInstaller, UpdateStage};

    struct FailingUpdateInstaller {
        service: Arc<FakeService>,
        sysproxy: InMemorySystemProxyBackend,
        attempts: AtomicUsize,
        saw_stopped_before_launch: AtomicBool,
    }

    impl UpdateInstaller for FailingUpdateInstaller {
        fn launch_installer(&self, _installer_path: &Path) -> Result<(), CoreError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let stopped =
                !self.service.running.load(Ordering::SeqCst) && !self.sysproxy.snapshot().enable;
            self.saw_stopped_before_launch
                .store(stopped, Ordering::SeqCst);
            Err(CoreError::UpdateCheck(
                "failed to launch NSIS installer: ShellExecuteW failed with code 5 while launching installer"
                    .into(),
            ))
        }
    }

    let installer_holder: Arc<Mutex<Option<Arc<FailingUpdateInstaller>>>> =
        Arc::new(Mutex::new(None));
    let holder_clone = Arc::clone(&installer_holder);

    let (mut h, yaml) = spawn_service_mode(SIMPLE_PROFILE, move |config, service, sysproxy| {
        let failing = Arc::new(FailingUpdateInstaller {
            service: Arc::clone(service),
            sysproxy: sysproxy.clone(),
            attempts: AtomicUsize::new(0),
            saw_stopped_before_launch: AtomicBool::new(false),
        });
        *holder_clone.lock().unwrap() = Some(Arc::clone(&failing));
        configure_update(config);
        config.update_installer = Some(failing as Arc<dyn UpdateInstaller>);
    });
    let installer = installer_holder.lock().unwrap().clone().expect("installer");

    h.activate(&yaml).await;
    let first_pid = h.handle.bus().start_kernel().await.expect("start kernel");
    h.handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("enable sysproxy");
    assert!(h.handle.snapshot().runtime.kernel_running);
    assert!(h.handle.snapshot().runtime.system_proxy_enabled);
    assert!(h.sysproxy.snapshot().enable);

    // Check and download update to reach ReadyToInstall.
    let _ = h
        .handle
        .bus()
        .check_for_updates()
        .await
        .expect("check updates");
    let installer_path = h
        .handle
        .bus()
        .download_update()
        .await
        .expect("download update");
    assert!(installer_path.is_file());

    // Launch fails (simulating cancelled UAC): kernel and OS system proxy MUST be restored!
    let err = h
        .handle
        .bus()
        .install_update()
        .await
        .expect_err("failing installer must propagate error");
    assert!(
        err.to_string().contains("code 5"),
        "expected UAC error detail: {err}"
    );
    assert_eq!(installer.attempts.load(Ordering::SeqCst), 1);
    assert!(
        installer.saw_stopped_before_launch.load(Ordering::SeqCst),
        "kernel and system proxy must be cleanly stopped before launching installer"
    );

    let snap = h.handle.snapshot();
    assert!(
        snap.runtime.kernel_running && h.service.running.load(Ordering::SeqCst),
        "kernel must automatically restart after installer launch failure: {:?}",
        snap.runtime
    );
    assert!(
        snap.runtime.kernel_pid.is_some_and(|pid| pid != first_pid),
        "restarted kernel should have a fresh PID (first={first_pid}, now={:?})",
        snap.runtime.kernel_pid
    );
    assert!(
        snap.runtime.system_proxy_enabled && h.sysproxy.snapshot().enable,
        "OS system proxy must be automatically restored after installer launch failure"
    );
    assert!(
        matches!(snap.runtime.update.stage, UpdateStage::Failed { .. }),
        "updater stage should record Failed after launch failure: {:?}",
        snap.runtime.update.stage
    );

    // A second cancellation coincides with a service restart failure.
    let bus = h.handle.bus();
    bus.download_update().await.unwrap();
    h.service.fail_start.store(true, Ordering::SeqCst);
    assert!(
        bus.install_update()
            .await
            .unwrap_err()
            .to_string()
            .contains("code 5")
    );
    assert_eq!(installer.attempts.load(Ordering::SeqCst), 2);
    assert!(!h.handle.snapshot().runtime.kernel_running);
    assert!(!h.sysproxy.snapshot().enable);
    assert!(h.handle.snapshot().settings.syncable.system_proxy_enabled);

    h.service.fail_start.store(false, Ordering::SeqCst);
    bus.start_kernel().await.expect("manual restart");
    assert!(h.handle.snapshot().runtime.kernel_running && h.sysproxy.snapshot().enable);

    h.handle.shutdown().await.expect("shutdown");
}
