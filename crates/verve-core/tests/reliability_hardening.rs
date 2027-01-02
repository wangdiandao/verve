//! Integration tests for Wave 2 CVR daily-driver reliability hardening:
//! - Non-blocking `AppCoordinator::run_loop` during slow delay tests & remote subscription fetches
//! - Clearing stale SQLite delay cache on probe timeout
//! - Live kernel crash watchdog restoring OS system proxy while preserving desired intent
//! - Transactional config reloads & profile refresh with real `last_known_good.yaml` rollback
//! - System Proxy Guard re-applying drifted OS proxy + OS-aware default bypass + WakeUp recovery
//! - `mixed_port` bindability precheck, fast `PATCH /configs` mode switch, `clash://` deep-link
//!   import with CVR headers, `--allow-sha256` service installation, `spawn_or_idle` dynamic binary
//!   path updates, and boot auto-start / `bootstrap_runtime`.

#[path = "reliability_hardening/service_probe.rs"]
mod service_probe;
#[path = "reliability_hardening/target_probe.rs"]
mod target_probe;

use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, ProfileSource};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchOptions, FetchedSubscription,
    FetchedSubscriptionDetails, MihomoCoordinatorBuilder, ServiceControlAction,
    ServiceControlBackend, SubscriptionFetcher,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyMode, ProxyNode, ProxyTopology, RemoteKernelStatus, RuleSnapshot,
    ServiceIpcClient, TelemetryKind, TelemetryStream,
};
use verve_sync::sha256_hex;
use verve_sys::{
    InMemorySystemProxyBackend, OsEvent, OsEventBus, SystemProxyBackend, SystemProxySnapshot,
    default_sysproxy_bypass,
};

#[derive(Default)]
struct ReliabilityKernelState {
    topology: Mutex<ProxyTopology>,
    fail_next_reload: AtomicBool,
    reload_calls: AtomicUsize,
    set_mode_calls: Mutex<Vec<ProxyMode>>,
    delay_gate: Option<watch::Receiver<bool>>,
    delay_started: Option<watch::Sender<bool>>,
    delays: Mutex<BTreeMap<String, Result<u16, String>>>,
    /// Live TUN state reported by `fetch_tun_active` (`None` = kernel cannot report it).
    tun_active: Mutex<Option<bool>>,
    tun_readbacks: AtomicUsize,
    dns_flushes: AtomicUsize,
    /// When `true`, `patch_config` succeeds instead of returning `Unsupported`.
    support_patch: AtomicBool,
    patch_calls: AtomicUsize,
    /// When set alongside `support_patch`, `patch_config` spawns a delayed flip of `tun_active`
    /// to `Some(true)` to simulate Mihomo creating the Wintun adapter asynchronously.
    patch_tun_ready_delay: Mutex<Option<Duration>>,
}

#[derive(Clone)]
struct ReliabilityMockKernel {
    state: Arc<ReliabilityKernelState>,
}

impl ReliabilityMockKernel {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        for name in ["hk-01", "jp-timeout"] {
            nodes.insert(
                name.to_owned(),
                ProxyNode {
                    name: name.to_owned(),
                    protocol: "vless".into(),
                    udp: true,
                    latest_delay_ms: None,
                    delay_state: Default::default(),
                    delay_tested_at_unix_secs: None,
                    dialer_proxy: None,
                    alive: true,
                },
            );
        }
        let topology = ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into(), "jp-timeout".into()],
                hidden: false,
                test_url: None,
            }],
            nodes,
        };
        let mut delays = BTreeMap::new();
        delays.insert("hk-01".into(), Ok(42));
        delays.insert("jp-timeout".into(), Err("timeout".into()));

        Self {
            state: Arc::new(ReliabilityKernelState {
                topology: Mutex::new(topology),
                fail_next_reload: AtomicBool::new(false),
                reload_calls: AtomicUsize::new(0),
                set_mode_calls: Mutex::new(Vec::new()),
                delay_gate: None,
                delay_started: None,
                delays: Mutex::new(delays),
                tun_active: Mutex::new(None),
                tun_readbacks: AtomicUsize::new(0),
                dns_flushes: AtomicUsize::new(0),
                support_patch: AtomicBool::new(false),
                patch_calls: AtomicUsize::new(0),
                patch_tun_ready_delay: Mutex::new(None),
            }),
        }
    }

    fn with_delay_gate(
        delay_started: watch::Sender<bool>,
        delay_gate: watch::Receiver<bool>,
    ) -> Self {
        let base = Self::new();
        let mut inner = ReliabilityKernelState {
            topology: Mutex::new(base.state.topology.lock().unwrap().clone()),
            fail_next_reload: AtomicBool::new(false),
            reload_calls: AtomicUsize::new(0),
            set_mode_calls: Mutex::new(Vec::new()),
            delay_gate: Some(delay_gate),
            delay_started: Some(delay_started),
            delays: Mutex::new(base.state.delays.lock().unwrap().clone()),
            tun_active: Mutex::new(None),
            tun_readbacks: AtomicUsize::new(0),
            dns_flushes: AtomicUsize::new(0),
            support_patch: AtomicBool::new(false),
            patch_calls: AtomicUsize::new(0),
            patch_tun_ready_delay: Mutex::new(None),
        };
        inner
            .delays
            .get_mut()
            .unwrap()
            .insert("hk-01".into(), Ok(35));
        Self {
            state: Arc::new(inner),
        }
    }
}

impl ProxyKernel for ReliabilityMockKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        self.state.reload_calls.fetch_add(1, Ordering::SeqCst);
        if self.state.fail_next_reload.swap(false, Ordering::SeqCst) {
            return Err(KernelError::Protocol(
                "simulated kernel reload failure".into(),
            ));
        }
        Ok(())
    }

    async fn set_mode(&self, mode: ProxyMode) -> Result<(), KernelError> {
        self.state.set_mode_calls.lock().unwrap().push(mode);
        Ok(())
    }

    async fn patch_config(&self, _patch: &serde_json::Value) -> Result<(), KernelError> {
        if !self.state.support_patch.load(Ordering::SeqCst) {
            return Err(KernelError::Unsupported(
                "mock kernel does not implement PATCH /configs",
            ));
        }
        self.state.patch_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(delay) = *self.state.patch_tun_ready_delay.lock().unwrap() {
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                *state.tun_active.lock().unwrap() = Some(true);
            });
        }
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(self.state.topology.lock().unwrap().clone())
    }

    async fn fetch_tun_active(&self) -> Result<Option<bool>, KernelError> {
        let active = *self.state.tun_active.lock().unwrap();
        self.state.tun_readbacks.fetch_add(1, Ordering::Relaxed);
        Ok(active)
    }

    async fn flush_dns_cache(&self) -> Result<(), KernelError> {
        self.state.dns_flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn test_delay(
        &self,
        name: &str,
        url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        if let Some(ref started) = self.state.delay_started {
            let _ = started.send(true);
        }
        if let Some(ref gate) = self.state.delay_gate {
            let mut rx = gate.clone();
            let _ = rx.wait_for(|&open| open).await;
        }
        let delays = self.state.delays.lock().unwrap();
        let res = delays.get(url).or_else(|| delays.get(name)).cloned();
        match res {
            Some(Ok(ms)) => Ok(ms),
            Some(Err(msg)) => Err(KernelError::Protocol(msg)),
            None => Err(KernelError::Timeout),
        }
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

struct GatedDetailedFetcher {
    started: watch::Sender<bool>,
    release: watch::Receiver<bool>,
    response: Mutex<Result<FetchedSubscriptionDetails, String>>,
}

impl SubscriptionFetcher for GatedDetailedFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.started.send(true);
            let mut rx = self.release.clone();
            let _ = rx.wait_for(|&open| open).await;
            let guard = self.response.lock().unwrap();
            match &*guard {
                Ok(det) => Ok(det.subscription.clone()),
                Err(msg) => Err(CoreError::Subscription(msg.clone())),
            }
        })
    }

    fn fetch_detailed_with_options<'a>(
        &'a self,
        _url: &'a str,
        _options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
    {
        Box::pin(async move {
            let _ = self.started.send(true);
            let mut rx = self.release.clone();
            let _ = rx.wait_for(|&open| open).await;
            let guard = self.response.lock().unwrap();
            match &*guard {
                Ok(det) => Ok(det.clone()),
                Err(msg) => Err(CoreError::Subscription(msg.clone())),
            }
        })
    }
}

struct InstantMockServiceIpc {
    running: AtomicBool,
}

impl InstantMockServiceIpc {
    fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
        }
    }
}

impl ServiceIpcClient for InstantMockServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            self.running.store(true, Ordering::SeqCst);
            Ok(9001)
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
            Ok(RemoteKernelStatus {
                running,
                pid: running.then_some(9001),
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
}

#[derive(Default)]
struct RecordingServiceControl {
    trusted_dirs: Mutex<Vec<PathBuf>>,
    allowed_sha256: Mutex<Vec<String>>,
}

impl ServiceControlBackend for RecordingServiceControl {
    fn install_service<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        let dirs = trusted_dirs.to_vec();
        Box::pin(async move {
            *self.trusted_dirs.lock().unwrap() = dirs;
            Ok(())
        })
    }

    fn install_service_with_options<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
        allowed_sha256_hex: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        let dirs = trusted_dirs.to_vec();
        let hashes = allowed_sha256_hex.to_vec();
        Box::pin(async move {
            *self.trusted_dirs.lock().unwrap() = dirs;
            *self.allowed_sha256.lock().unwrap() = hashes;
            Ok(())
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move { Ok(()) })
    }
}

fn create_dummy_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write dummy file");
    path
}

fn create_short_lived_crashing_script(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("crash-mihomo.cmd");
        std::fs::write(
            &path,
            "@echo off\r\nping -n 2 127.0.0.1 >nul\r\necho simulated-crash 1>&2\r\nexit /b 1\r\n",
        )
        .expect("write windows crash script");
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("crash-mihomo.sh");
        std::fs::write(
            &path,
            "#!/bin/sh\nsleep 0.35\necho simulated-crash >&2\nexit 1\n",
        )
        .expect("write unix crash script");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }
}

#[tokio::test]
async fn coordinator_is_non_blocking_during_slow_delay_test_and_fetch_and_clears_stale_delays() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    // Pre-seed a stale cached delay for `jp-timeout` in SQLite `state.db`.
    cfg_mgr
        .open_state_store()
        .unwrap()
        .set_delay_ms("jp-timeout", 123, 1_700_000_000)
        .unwrap();

    let (delay_started_tx, mut delay_started_rx) = watch::channel(false);
    let (delay_gate_tx, delay_gate_rx) = watch::channel(false);
    let kernel = Arc::new(ReliabilityMockKernel::with_delay_gate(
        delay_started_tx,
        delay_gate_rx,
    ));

    let (fetch_started_tx, mut fetch_started_rx) = watch::channel(false);
    let (fetch_gate_tx, fetch_gate_rx) = watch::channel(false);
    let fetcher = Arc::new(GatedDetailedFetcher {
        started: fetch_started_tx,
        release: fetch_gate_rx,
        response: Mutex::new(Ok(FetchedSubscriptionDetails {
            subscription: FetchedSubscription {
                raw_yaml: "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n".into(),
                suggested_name: Some("Slow Sub".into()),
                usage: None,
            },
            update_interval_mins: Some(720),
            web_page_url: Some("https://provider.example.com".into()),
            not_modified: false,
            etag: None,
            last_modified: None,
            redirect_hops: 0,
        })),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("non-blocking-test"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Verify stale delay currently overlays before the batch probe runs.
    handle.bus().refresh_proxies().await.unwrap();
    assert_eq!(
        handle.snapshot().proxies.nodes["jp-timeout"].latest_delay_ms,
        Some(123)
    );

    // Launch slow batch delay test and slow remote import concurrently.
    let bus_delay = handle.bus().clone();
    let delay_task = tokio::spawn(async move {
        bus_delay
            .test_group_delay("Proxy", "http://example.com", Duration::from_secs(2))
            .await
    });
    let bus_fetch = handle.bus().clone();
    let fetch_task = tokio::spawn(async move {
        bus_fetch
            .import_remote_profile("https://sub.example.com/slow.yaml", None)
            .await
    });

    tokio::time::timeout(
        Duration::from_secs(2),
        delay_started_rx.wait_for(|&started| started),
    )
    .await
    .expect("delay probe must start")
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        fetch_started_rx.wait_for(|&started| started),
    )
    .await
    .expect("subscription fetch must start")
    .unwrap();

    // The mock rules query exercises the coordinator without filesystem writes.
    let t0 = Instant::now();
    tokio::time::timeout(Duration::from_millis(500), handle.bus().refresh_rules())
        .await
        .expect("the coordinator must serve commands while both gates are closed")
        .expect("mock rules query");
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "rules query blocked the runtime"
    );

    // Both durable writes must finish before either slow operation is released.
    let confirm = !handle.snapshot().settings.syncable.confirm_on_exit;
    tokio::time::timeout(Duration::from_secs(2), async {
        handle
            .bus()
            .set_proxy_mode(ProxyMode::Global)
            .await
            .expect("mode switch");
        handle
            .bus()
            .set_confirm_on_exit(confirm)
            .await
            .expect("settings write");
    })
    .await
    .expect("saving settings must not wait for the delay probe or fetch");
    assert!(!delay_task.is_finished() && !fetch_task.is_finished());
    assert_eq!(handle.snapshot().runtime.proxy_mode, ProxyMode::Global);
    let saved = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert_eq!(saved.proxy_mode, "global");
    assert_eq!(saved.confirm_on_exit, confirm);

    // Release both gates and verify results + stale delay clearing.
    let _ = delay_gate_tx.send(true);
    let _ = fetch_gate_tx.send(true);

    let delay_results = delay_task.await.unwrap().expect("batch delay succeeds");
    assert_eq!(delay_results.get("hk-01"), Some(&Some(35)));
    assert_eq!(delay_results.get("jp-timeout"), Some(&None));

    // Refreshing proxies again MUST NOT resurrect the stale 123ms latency from SQLite!
    handle.bus().refresh_proxies().await.unwrap();
    assert_eq!(
        handle.snapshot().proxies.nodes["hk-01"].latest_delay_ms,
        Some(35)
    );
    assert_eq!(
        handle.snapshot().proxies.nodes["jp-timeout"].latest_delay_ms,
        None,
        "timed-out node must clear stale cached latency in SQLite state.db"
    );

    let imported = fetch_task.await.unwrap().expect("remote import succeeds");
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .profile_web_page_url(&imported.id),
        Some("https://provider.example.com")
    );
    match imported.source {
        ProfileSource::Remote {
            update_interval_mins,
            ..
        } => assert_eq!(update_interval_mins, Some(720)),
        ProfileSource::Local => panic!("expected remote profile"),
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn kernel_crash_watchdog_restores_os_sysproxy_and_preserves_desired_intent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = create_short_lived_crashing_script(dir.path());
    let original = SystemProxySnapshot {
        enable: false,
        host: String::new(),
        port: 0,
        bypass: String::new(),
    };
    let sysproxy_backend = InMemorySystemProxyBackend::new(original.clone());
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(ReliabilityMockKernel::new()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("crash-watchdog"),
            kernel_binary_path: Some(script),
            kernel_watchdog_interval: Duration::from_millis(40),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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
    handle
        .bus()
        .start_kernel()
        .await
        .expect("start crashing script");
    handle.bus().set_system_proxy(true).await.unwrap();

    assert!(handle.snapshot().runtime.kernel_running);
    assert!(handle.snapshot().runtime.system_proxy_enabled);
    assert!(sysproxy_backend.snapshot().enable);

    // Wait for the short-lived process to exit and the watchdog tick to fire.
    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.snapshot().runtime.kernel_running && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let snap = handle.snapshot();
    assert!(
        !snap.runtime.kernel_running,
        "watchdog must mark kernel stopped"
    );
    assert!(
        !snap.runtime.system_proxy_enabled,
        "watchdog must clear applied system proxy so user internet is not blackholed"
    );
    assert!(
        snap.runtime
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("exited unexpectedly")),
        "watchdog must surface crash diagnostic: {:?}",
        snap.runtime.last_error
    );
    assert_eq!(
        sysproxy_backend.snapshot(),
        original,
        "OS system proxy must be restored immediately on unexpected kernel crash"
    );
    assert!(
        snap.settings.syncable.system_proxy_enabled,
        "desired syncable.system_proxy_enabled must remain preserved for recovery/restart"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn transactional_reloads_rollback_active_yaml_and_profile_yaml_on_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dummy_bin = create_dummy_file(dir.path(), "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let (fetch_started_tx, _fetch_started_rx) = watch::channel(false);
    let (_fetch_gate_tx, fetch_gate_rx) = watch::channel(true);
    let fetcher = Arc::new(GatedDetailedFetcher {
        started: fetch_started_tx,
        release: fetch_gate_rx,
        response: Mutex::new(Ok(FetchedSubscriptionDetails {
            subscription: FetchedSubscription {
                raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: v1, type: ss, server: a.example, port: 443 }\nrules:\n  - MATCH,DIRECT\n".into(),
                suggested_name: Some("Sub".into()),
                usage: None,
            },
            update_interval_mins: None,
            web_page_url: None,
            not_modified: false,
            etag: None,
            last_modified: None,
            redirect_hops: 0,
        })),
    });

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let runtime_dir = cfg_mgr.runtime_dir();
    let profiles_dir = cfg_mgr.profiles_dir();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://tx-rollback",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("tx-rollback"),
            kernel_binary_path: Some(dummy_bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Import & activate remote profile v1 and start kernel.
    let entry = handle
        .bus()
        .import_remote_profile("https://sub.example.com/v1.yaml", Some("Sub".into()))
        .await
        .expect("import v1");
    handle.bus().activate_profile(&entry.id).await.unwrap();
    handle.bus().start_kernel().await.unwrap();

    let good_active_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(good_active_yaml.contains("mixed-port: 7897"));
    let good_active_doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&good_active_yaml).unwrap();
    assert_ne!(
        good_active_doc
            .get("tun")
            .and_then(|t| t.get("enable"))
            .and_then(|v| v.as_bool()),
        Some(true),
        "initial active.yaml must not have tun.enable: true"
    );

    // 1. Failing reload during SetTunEnabled(true) rolls back active.yaml and preserves tun_enabled=false.
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    let err = handle
        .bus()
        .set_tun_enabled(true)
        .await
        .expect_err("failed TUN reload must return Err");
    assert!(matches!(err, CoreError::Kernel(_)));
    assert!(!handle.snapshot().runtime.tun_enabled);
    assert!(!handle.snapshot().settings.syncable.tun_enabled);
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        good_active_yaml,
        "active.yaml must be rolled back from last_known_good.yaml on TUN reload failure"
    );

    // 2. Failing reload during UpdateNetworkSettings rolls back active.yaml and preserves mixed_port=7897.
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    let net_err = handle
        .bus()
        .update_network_settings(18888, true, true, vec!["corp.lan".into()])
        .await
        .expect_err("failed network reload must return Err");
    assert!(matches!(net_err, CoreError::Kernel(_)));
    assert_eq!(handle.snapshot().runtime.mixed_port, 7897);
    assert!(!handle.snapshot().settings.syncable.allow_lan);
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        good_active_yaml
    );

    // 3. Failing reload during RefreshProfile restores previous profiles/<id>.yaml AND active.yaml.
    let v1_profile_yaml = std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    *fetcher.response.lock().unwrap() = Ok(FetchedSubscriptionDetails {
        subscription: FetchedSubscription {
            raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: broken-v2, type: ss, server: b.example, port: 443 }\nrules:\n  - MATCH,DIRECT\n".into(),
            suggested_name: Some("Sub".into()),
            usage: None,
        },
        update_interval_mins: None,
        web_page_url: None,
        not_modified: false,
        etag: None,
        last_modified: None,
        redirect_hops: 0,
    });
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    let refresh_err = handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect_err("failed refresh reload must return Err");
    assert!(matches!(refresh_err, CoreError::Kernel(_)));
    assert_eq!(
        std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap(),
        v1_profile_yaml,
        "previous profile YAML must be restored when refresh reload fails"
    );
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        good_active_yaml
    );

    let bus = handle.bus();
    let id = entry.id;
    assert!(
        bus.subscription_history(id.clone())
            .await
            .unwrap()
            .revisions
            .is_empty()
    );
    // Apply a prepared preview, then fail the first attempt to restore its predecessor.
    let preview = bus.preview_refresh(id.clone()).await.unwrap();
    bus.apply_refresh(preview).await.unwrap();
    let history = bus.subscription_history(id.clone()).await.unwrap();
    assert_eq!(history.revisions.len(), 1);
    let revision = history.revisions[0].id;
    let v2_yaml = std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    assert_ne!(v2_yaml, v1_profile_yaml);
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    assert!(
        bus.restore_subscription_revision(id.clone(), revision)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap(),
        v2_yaml
    );
    assert_eq!(bus.subscription_history(id.clone()).await.unwrap(), history);
    bus.restore_subscription_revision(id.clone(), revision)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap(),
        v1_profile_yaml
    );
    assert_eq!(
        std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap(),
        good_active_yaml
    );
    assert!(
        handle
            .snapshot()
            .profiles
            .paused_subscription_ids
            .contains(&id)
    );
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn sysproxy_guard_default_bypass_wake_recovery_and_tun_coexistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dummy_bin = create_dummy_file(dir.path(), "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let os_events = OsEventBus::default();

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://sysproxy-guard",
        )),
        Arc::new(ReliabilityMockKernel::new()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("sysproxy-guard"),
            kernel_binary_path: Some(dummy_bin),
            kernel_watchdog_interval: Duration::from_millis(30),
            sysproxy_guard_interval_override: Some(Duration::from_millis(40)),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            os_events: Some(os_events.clone()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();

    // Default OS bypass entries must be merged automatically when `use_default_bypass == true`.
    let applied = sysproxy_backend.snapshot();
    assert!(applied.enable);
    for expected in default_sysproxy_bypass().iter().take(2) {
        assert!(
            applied.bypass.contains(expected),
            "applied bypass `{}` must contain OS default entry `{expected}`",
            applied.bypass
        );
    }

    // Externally tamper OS system proxy; System Proxy Guard must re-apply automatically!
    sysproxy_backend
        .apply(&SystemProxySnapshot {
            enable: false,
            host: "10.0.0.9".into(),
            port: 9999,
            bypass: String::new(),
        })
        .unwrap();
    assert!(!sysproxy_backend.snapshot().enable);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !sysproxy_backend.snapshot().enable && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        sysproxy_backend.snapshot().enable && sysproxy_backend.snapshot().port == 7897,
        "System Proxy Guard must restore Verve takeover after external overwrite"
    );

    // Tamper again and verify immediate recovery on OsEvent::WakeUp.
    sysproxy_backend
        .apply(&SystemProxySnapshot::default())
        .unwrap();
    os_events.emit(OsEvent::WakeUp);
    let deadline2 = Instant::now() + Duration::from_secs(2);
    while !sysproxy_backend.snapshot().enable && Instant::now() < deadline2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sysproxy_backend.snapshot().enable);

    // Disabling default bypass removes default entries from applied OS bypass immediately.
    handle
        .bus()
        .set_use_default_bypass(false)
        .await
        .expect("disable default bypass");
    assert!(sysproxy_backend.snapshot().bypass.is_empty());

    // Enabling `auto_disable_sysproxy_on_tun` automatically disables OS proxy when TUN turns on.
    handle
        .bus()
        .set_auto_disable_sysproxy_on_tun(true)
        .await
        .unwrap();
    handle.bus().set_tun_enabled(true).await.unwrap();
    assert!(handle.snapshot().runtime.tun_enabled);
    assert!(!handle.snapshot().runtime.system_proxy_enabled);
    assert!(!sysproxy_backend.snapshot().enable);

    handle.shutdown().await.unwrap();
}

async fn spawn_truthfulness_coordinator(
    dir: &Path,
    session: &str,
    kernel: Arc<ReliabilityMockKernel>,
    sysproxy_backend: &InMemorySystemProxyBackend,
) -> verve_core::CoordinatorHandle<ReliabilityMockKernel> {
    let dummy_bin = create_dummy_file(dir, "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let cfg_mgr = ConfigManager::open(dir).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            format!("pipe://{session}"),
        )),
        kernel,
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session(session),
            kernel_binary_path: Some(dummy_bin),
            kernel_watchdog_interval: Duration::from_millis(30),
            sysproxy_guard_interval_override: Some(Duration::from_millis(40)),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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
    handle
}

async fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !cond() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

#[tokio::test]
async fn system_proxy_switch_reads_back_os_state_when_guard_is_disabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle =
        spawn_truthfulness_coordinator(dir.path(), "sysproxy-readback", kernel, &sysproxy_backend)
            .await;

    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_sysproxy_guard(false, None).await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(handle.snapshot().runtime.system_proxy_enabled);

    // Another app (or the user) points the OS proxy elsewhere while the guard is off.
    let foreign = SystemProxySnapshot {
        enable: true,
        host: "10.0.0.9".into(),
        port: 9999,
        bypass: String::new(),
    };
    sysproxy_backend.apply(&foreign).unwrap();

    assert!(
        wait_until(|| !handle.snapshot().runtime.system_proxy_enabled).await,
        "switch must follow the OS read-back even with the guard disabled"
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        sysproxy_backend.snapshot(),
        foreign,
        "guard disabled: Verve must not re-apply its takeover"
    );
    assert!(
        handle.snapshot().settings.syncable.system_proxy_enabled,
        "the persisted intent is kept"
    );

    // Takeover was relinquished, so stopping the kernel must not clobber the newer OS proxy.
    handle.bus().stop_kernel().await.unwrap();
    assert_eq!(sysproxy_backend.snapshot(), foreign);
    assert!(!handle.snapshot().runtime.system_proxy_enabled);

    // The intent is re-applied on the next start.
    handle.bus().start_kernel().await.unwrap();
    let applied = sysproxy_backend.snapshot();
    assert!(applied.enable && applied.port == 7897);
    assert!(handle.snapshot().runtime.system_proxy_enabled);

    // Turning the switch off really turns the OS proxy off and the read-back agrees.
    handle.bus().set_system_proxy(false).await.unwrap();
    assert!(!handle.snapshot().runtime.system_proxy_enabled);
    let after = sysproxy_backend.snapshot();
    assert!(!(after.enable && after.port == 7897));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_switch_reflects_live_kernel_tun_state_and_reverts_intent_on_device_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "tun-truth",
        Arc::clone(&kernel),
        &sysproxy_backend,
    )
    .await;

    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    handle
        .bus()
        .set_auto_disable_sysproxy_on_tun(true)
        .await
        .unwrap();

    // Mihomo cannot create the TUN device: the switch must stay OFF with an actionable error.
    *kernel.state.tun_active.lock().unwrap() = Some(false);
    let err = handle
        .bus()
        .set_tun_enabled(true)
        .await
        .expect_err("TUN must not report success when the device is not up");
    assert!(matches!(err, CoreError::TunUnavailable(_)), "{err:?}");
    assert!(err.to_string().contains("could not create the TUN device"));
    let snap = handle.snapshot();
    assert!(!snap.runtime.tun_enabled);
    assert!(!snap.settings.syncable.tun_enabled, "intent is reverted");
    assert!(
        snap.runtime
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("TUN device"))
    );
    assert!(
        snap.runtime.system_proxy_enabled && sysproxy_backend.snapshot().enable,
        "auto-disable of the system proxy must not run when TUN failed"
    );

    // Device comes up: switch ON, stale TUN error cleared.
    *kernel.state.tun_active.lock().unwrap() = Some(true);
    handle.bus().set_tun_enabled(true).await.unwrap();
    let snap = handle.snapshot();
    assert!(snap.runtime.tun_enabled);
    assert!(snap.runtime.last_error.is_none());

    // Device disappears later: the periodic read-back turns the switch OFF.
    *kernel.state.tun_active.lock().unwrap() = Some(false);
    assert!(
        wait_until(|| !handle.snapshot().runtime.tun_enabled).await,
        "periodic read-back must publish the lost TUN device"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_cold_boot_grace_window_suppresses_premature_error_across_readbacks_and_network_changes()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let os_events = OsEventBus::new(16);
    let kernel = Arc::new(ReliabilityMockKernel::new());
    // Simulate cold-boot Wintun PnP initialization: Mihomo answers its controller while the TUN
    // adapter is still coming up (`tun.enable == false`).
    *kernel.state.tun_active.lock().unwrap() = Some(false);

    let dummy_bin = create_dummy_file(dir.path(), "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();
    let mut syncable = cfg_mgr.load_syncable().unwrap();
    syncable.tun_enabled = true;
    syncable.system_proxy_enabled = true;
    cfg_mgr.save_syncable(&syncable).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://tun-cold-boot",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("tun-cold-boot"),
            kernel_binary_path: Some(dummy_bin),
            kernel_watchdog_interval: Duration::from_millis(25),
            sysproxy_guard_interval_override: Some(Duration::from_millis(30)),
            tun_start_verify_timeout_override: Some(Duration::from_secs(30)),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            os_events: Some(os_events.clone()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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

    tokio::time::timeout(Duration::from_secs(10), handle.bus().start_kernel())
        .await
        .expect("kernel startup stalled")
        .unwrap();
    let snap = handle.snapshot();
    assert!(kernel.state.tun_readbacks.load(Ordering::Relaxed) > 0);
    assert!(
        snap.runtime.tun_verifying,
        "start_kernel must return while TUN verification is pending"
    );
    assert!(snap.runtime.kernel_running);
    assert!(snap.runtime.system_proxy_enabled);
    assert!(sysproxy_backend.snapshot().enable);
    assert!(!snap.runtime.tun_enabled);
    assert!(
        snap.runtime.last_error.is_none(),
        "premature TUN error published during startup grace window: {:?}",
        snap.runtime.last_error
    );

    // The DNS flush marks delivery of the debounced network change to the kernel.
    let flushes = kernel.state.dns_flushes.load(Ordering::Relaxed);
    os_events.emit(OsEvent::NetworkChanged);
    os_events.emit(OsEvent::NetworkChanged);
    assert!(
        wait_until(|| kernel.state.dns_flushes.load(Ordering::Relaxed) > flushes).await,
        "network change was not processed"
    );
    let reads = kernel.state.tun_readbacks.load(Ordering::Relaxed);
    assert!(
        wait_until(|| kernel.state.tun_readbacks.load(Ordering::Relaxed) >= reads + 2).await,
        "TUN read-backs stalled after the network change"
    );
    let mid = handle.snapshot();
    assert!(mid.runtime.tun_verifying);
    assert!(!mid.runtime.tun_enabled);
    assert!(
        mid.runtime.last_error.is_none(),
        "read-back or network_changed emitted premature TUN error during grace window: {:?}",
        mid.runtime.last_error
    );

    // Wintun finishes starting within the grace window: the coordinator must pick it up
    // automatically and flip `runtime.tun_enabled` ON with zero errors.
    *kernel.state.tun_active.lock().unwrap() = Some(true);
    assert!(
        wait_until(|| handle.snapshot().runtime.tun_enabled).await,
        "TUN switch must turn ON automatically once the device finishes coming up"
    );
    let recovered = handle.snapshot();
    assert!(!recovered.runtime.tun_verifying);
    assert!(recovered.runtime.last_error.is_none());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_startup_grace_window_reports_failure_after_deadline_and_sysproxy_toggle_preserves_tun_error()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    *kernel.state.tun_active.lock().unwrap() = Some(false);

    let dummy_bin = create_dummy_file(dir.path(), "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();
    let mut syncable = cfg_mgr.load_syncable().unwrap();
    syncable.tun_enabled = true;
    syncable.system_proxy_enabled = true;
    cfg_mgr.save_syncable(&syncable).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://tun-grace-timeout",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("tun-grace-timeout"),
            kernel_binary_path: Some(dummy_bin),
            kernel_watchdog_interval: Duration::from_millis(25),
            sysproxy_guard_interval_override: Some(Duration::from_millis(30)),
            tun_start_verify_timeout_override: Some(Duration::from_millis(120)),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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
    handle.bus().start_kernel().await.unwrap();

    // Once the grace window expires with TUN still down, the real failure must be published.
    assert!(
        wait_until(|| {
            handle
                .snapshot()
                .runtime
                .last_error
                .as_deref()
                .is_some_and(|err| err.contains("TUN device"))
        })
        .await,
        "expired startup grace window must report TUN device failure"
    );
    let expired = handle.snapshot();
    assert!(!expired.runtime.tun_verifying);
    assert!(!expired.runtime.tun_enabled);

    // Toggling OS System Proxy must not clobber the active TUN-unavailable error.
    handle.bus().set_system_proxy(false).await.unwrap();
    assert!(
        handle
            .snapshot()
            .runtime
            .last_error
            .as_deref()
            .is_some_and(|err| err.contains("TUN device")),
        "disabling system proxy must preserve active TUN error"
    );
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(
        handle
            .snapshot()
            .runtime
            .last_error
            .as_deref()
            .is_some_and(|err| err.contains("TUN device")),
        "enabling system proxy must preserve active TUN error"
    );

    // When the device later comes up, periodic read-back turns TUN ON and clears the stale error.
    *kernel.state.tun_active.lock().unwrap() = Some(true);
    assert!(
        wait_until(|| {
            let snap = handle.snapshot();
            snap.runtime.tun_enabled && snap.runtime.last_error.is_none()
        })
        .await,
        "TUN recovery must clear the stale TUN error"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tun_toggle_via_patch_waits_for_async_device_creation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    kernel.state.support_patch.store(true, Ordering::SeqCst);

    let dummy_bin = create_dummy_file(dir.path(), "dummy-mihomo.bin", b"fake-mihomo-binary");
    let ipc = Arc::new(InstantMockServiceIpc::new());
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();
    // Enable DNS override up front so toggling TUN only changes the `tun` mapping and uses the
    // in-place `PATCH /configs` apply plan.
    let mut syncable = cfg_mgr.load_syncable().unwrap();
    syncable.dns.enabled = true;
    cfg_mgr.save_syncable(&syncable).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://tun-patch-toggle",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("tun-patch-toggle"),
            kernel_binary_path: Some(dummy_bin),
            kernel_watchdog_interval: Duration::from_millis(30),
            sysproxy_guard_interval_override: Some(Duration::from_millis(40)),
            tun_start_verify_timeout_override: Some(Duration::from_millis(250)),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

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
    handle.bus().start_kernel().await.unwrap();

    // 1. Explicit toggle via PATCH /configs when Wintun finishes ~60ms later must wait and succeed.
    *kernel.state.tun_active.lock().unwrap() = Some(false);
    *kernel.state.patch_tun_ready_delay.lock().unwrap() = Some(Duration::from_millis(60));
    handle
        .bus()
        .set_tun_enabled(true)
        .await
        .expect("explicit TUN toggle must wait for async Wintun creation");
    assert!(
        kernel.state.patch_calls.load(Ordering::SeqCst) >= 1,
        "TUN toggle with DNS already active must use PATCH /configs"
    );
    let snap = handle.snapshot();
    assert!(snap.runtime.tun_enabled);
    assert!(snap.settings.syncable.tun_enabled);
    assert!(snap.runtime.last_error.is_none());

    // 2. Explicit toggle via PATCH /configs when device never comes up must time out and revert.
    handle.bus().set_tun_enabled(false).await.unwrap();
    *kernel.state.tun_active.lock().unwrap() = Some(false);
    *kernel.state.patch_tun_ready_delay.lock().unwrap() = None;
    let err = handle
        .bus()
        .set_tun_enabled(true)
        .await
        .expect_err("explicit TUN toggle must fail after timeout when device stays down");
    assert!(matches!(err, CoreError::TunUnavailable(_)), "{err:?}");
    let after = handle.snapshot();
    assert!(!after.runtime.tun_enabled);
    assert!(!after.settings.syncable.tun_enabled);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn unsupported_custom_bypass_entries_are_surfaced_not_silently_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle =
        spawn_truthfulness_coordinator(dir.path(), "bypass-dropped", kernel, &sysproxy_backend)
            .await;
    assert!(handle.snapshot().runtime.sysproxy_bypass_dropped.is_empty());

    let custom = vec!["*.corp.example".to_owned(), "fc00::/7".to_owned()];
    let expected = verve_sys::resolve_sysproxy_bypass(&custom, false).dropped;
    if cfg!(windows) {
        assert_eq!(expected, vec!["fc00::/7".to_owned()]);
    }
    handle
        .bus()
        .update_network_settings(7897, false, false, custom)
        .await
        .expect("saving settings with unsupported entries still succeeds");
    assert_eq!(handle.snapshot().runtime.sysproxy_bypass_dropped, expected);

    handle
        .bus()
        .update_network_settings(7897, false, false, vec!["*.corp.example".to_owned()])
        .await
        .unwrap();
    assert!(handle.snapshot().runtime.sysproxy_bypass_dropped.is_empty());

    // Verify combined default + custom WinINET ceiling diagnostics honor `use_default_bypass`:
    // a ~1500-char custom list fits alone, yields only extended 100.64.0.0/10 when defaults are on,
    // and clears the warning when defaults are turned off; a ~2100-char list reports custom overflow.
    #[cfg(windows)]
    {
        let custom_1500: Vec<String> = (0..52)
            .map(|idx| format!("svc-{idx:02}.corp-intranet.example"))
            .collect();
        handle
            .bus()
            .update_network_settings(7897, false, false, custom_1500.clone())
            .await
            .unwrap();
        assert_eq!(
            handle.snapshot().runtime.sysproxy_bypass_dropped,
            vec!["100.64.0.0/10".to_owned()]
        );

        handle
            .bus()
            .update_sysproxy_policy(Some(false), None, None, None)
            .await
            .unwrap();
        assert!(
            handle.snapshot().runtime.sysproxy_bypass_dropped.is_empty(),
            "disabling default presets frees budget for the 1500-char custom list"
        );

        let custom_2100: Vec<String> = (0..73)
            .map(|idx| format!("svc-{idx:02}.corp-intranet.example"))
            .collect();
        handle
            .bus()
            .update_network_settings(7897, false, false, custom_2100)
            .await
            .unwrap();
        assert!(
            handle
                .snapshot()
                .runtime
                .sysproxy_bypass_dropped
                .iter()
                .any(|entry| entry.starts_with("svc-")),
            "2100-char custom bypass must surface truncated entries"
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn port_precheck_fast_mode_switch_deep_link_sha256_service_dynamic_binary_and_boot_autostart()
{
    let dir = tempfile::tempdir().expect("tempdir");
    let dummy_bytes = b"mihomo-binary-payload-for-sha256-pin";
    let expected_sha256 = sha256_hex(dummy_bytes);
    let dummy_bin = create_dummy_file(dir.path(), "mihomo.bin", dummy_bytes);

    let ipc = Arc::new(InstantMockServiceIpc::new());
    let service_ctrl = Arc::new(RecordingServiceControl::default());
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let sysproxy_backend = InMemorySystemProxyBackend::default();
    let (dl_started_tx, _dl_started_rx) = watch::channel(false);
    let (_dl_gate_tx, dl_gate_rx) = watch::channel(true);
    let fetcher = Arc::new(GatedDetailedFetcher {
        started: dl_started_tx,
        release: dl_gate_rx,
        response: Mutex::new(Ok(FetchedSubscriptionDetails {
            subscription: FetchedSubscription {
                raw_yaml: "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n".into(),
                suggested_name: Some("HeaderName".into()),
                usage: None,
            },
            update_interval_mins: Some(360),
            web_page_url: Some("https://dash.example.com".into()),
            not_modified: false,
            etag: None,
            last_modified: None,
            redirect_hops: 0,
        })),
    });

    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://misc-hardening",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("misc-hardening"),
            kernel_binary_path: Some(dummy_bin.clone()),
            precheck_mixed_port: true,
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            service_control_backend: Some(
                Arc::clone(&service_ctrl) as Arc<dyn ServiceControlBackend>
            ),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Deep-link import (`clash://install-config?url=...&name=...`).
    let imported = handle
        .bus()
        .import_deep_link(
            "clash://install-config?url=https%3A%2F%2Fsub.example.com%2Fcfg&name=DeepLinkSub",
        )
        .await
        .expect("deep link import");
    assert_eq!(imported.name, "DeepLinkSub");
    assert_eq!(
        handle
            .snapshot()
            .settings
            .syncable
            .profile_web_page_url(&imported.id),
        Some("https://dash.example.com")
    );

    // 2. Port conflict precheck blocks changing mixed_port to an already-bound TCP port.
    let occupied = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    let busy_port = occupied.local_addr().unwrap().port();
    let port_err = handle
        .bus()
        .update_network_settings(busy_port, false, false, Vec::new())
        .await
        .expect_err("bound port must fail precheck");
    assert!(matches!(
        port_err,
        CoreError::PortInUse { port, .. } if port == busy_port
    ));
    assert_eq!(handle.snapshot().runtime.mixed_port, 7897);

    // Switch to a guaranteed-free ephemeral port so start_kernel succeeds even if 7897 is busy.
    let free_port = {
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        probe.local_addr().unwrap().port()
    };
    handle
        .bus()
        .update_network_settings(free_port, false, false, Vec::new())
        .await
        .unwrap();
    drop(occupied);

    // 3. Fast `PATCH /configs` mode switch uses `set_mode` WITHOUT calling `reload_config`.
    handle.bus().activate_profile(&imported.id).await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    let reloads_before = kernel.state.reload_calls.load(Ordering::SeqCst);
    handle
        .bus()
        .set_proxy_mode(ProxyMode::Global)
        .await
        .unwrap();
    assert_eq!(
        kernel.state.reload_calls.load(Ordering::SeqCst),
        reloads_before,
        "set_proxy_mode must use fast PATCH /configs set_mode without reload_config"
    );
    assert_eq!(
        *kernel.state.set_mode_calls.lock().unwrap(),
        vec![ProxyMode::Global]
    );

    // 4. Service installation computes and forwards `--allow-sha256` for the resolved binary.
    handle
        .bus()
        .service_action(ServiceControlAction::Install)
        .await
        .unwrap();
    assert_eq!(
        *service_ctrl.allowed_sha256.lock().unwrap(),
        vec![expected_sha256]
    );

    // 5. Preserve desired sysproxy across shutdown & verify `auto_start_on_boot` re-applies it!
    handle.bus().set_system_proxy(true).await.unwrap();
    handle.shutdown().await.unwrap();
    assert!(!sysproxy_backend.snapshot().enable);

    let cfg_mgr_reboot = ConfigManager::open(dir.path()).expect("reopen config");
    let mut handle_reboot = AppCoordinator::spawn(
        cfg_mgr_reboot,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://misc-hardening-reboot",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("misc-hardening-reboot"),
            kernel_binary_path: Some(dummy_bin.clone()),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(sysproxy_backend.clone())),
            ..Default::default()
        }
        .with_auto_start_on_boot(true),
    )
    .expect("spawn rebooted coordinator");

    let deadline = Instant::now() + Duration::from_secs(2);
    while (!handle_reboot.snapshot().runtime.kernel_running
        || !handle_reboot.snapshot().runtime.system_proxy_enabled)
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        handle_reboot.snapshot().runtime.kernel_running,
        "auto_start_on_boot must start kernel for active profile"
    );
    assert!(
        handle_reboot.snapshot().runtime.system_proxy_enabled && sysproxy_backend.snapshot().enable,
        "auto_start_on_boot must re-apply preserved desired system_proxy_enabled intent"
    );
    handle_reboot.shutdown().await.unwrap();

    // 6. `MihomoCoordinatorBuilder::spawn_or_idle` works without a binary and updates dynamically.
    let idle_dir = tempfile::tempdir().expect("idle tempdir");
    let mut idle_handle = MihomoCoordinatorBuilder::new(idle_dir.path())
        .system_proxy_backend(Arc::new(InMemorySystemProxyBackend::default()))
        .spawn_or_idle()
        .expect("spawn_or_idle must succeed even when mihomo binary is missing");
    idle_handle
        .bus()
        .set_mihomo_binary_path(Some(dummy_bin.clone()))
        .await
        .expect("set_mihomo_binary_path must succeed");
    assert_eq!(idle_handle.kernel().binary_path(), dummy_bin);
    idle_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn set_mihomo_binary_path_validates_updates_dynamic_kernel_and_resets_to_auto_detect() {
    use verve_core::MihomoBinaryResolution;

    let dir = tempfile::tempdir().expect("tempdir");
    let custom_bin = dir.path().join("custom-mihomo.exe");
    std::fs::write(&custom_bin, b"stub-mihomo-binary").expect("write stub binary");
    let missing_bin = dir.path().join("does-not-exist-mihomo.exe");

    let mut handle = MihomoCoordinatorBuilder::new(dir.path())
        .system_proxy_backend(Arc::new(InMemorySystemProxyBackend::default()))
        .spawn_or_idle()
        .expect("spawn_or_idle must succeed");

    // 1. Non-existent path must be rejected with InvalidInput and leave local.toml untouched.
    let err = handle
        .bus()
        .set_mihomo_binary_path(Some(missing_bin))
        .await
        .expect_err("non-existent path must fail validation");
    assert!(
        matches!(err, CoreError::InvalidInput(_)),
        "expected InvalidInput, got {err:?}"
    );
    assert!(
        handle
            .snapshot()
            .settings
            .local
            .mihomo_binary_path
            .is_none()
    );

    // 2. Directory path must also be rejected.
    let dir_err = handle
        .bus()
        .set_mihomo_binary_path(Some(dir.path().to_path_buf()))
        .await
        .expect_err("directory path must fail validation");
    assert!(
        matches!(dir_err, CoreError::InvalidInput(_)),
        "expected InvalidInput for directory, got {dir_err:?}"
    );

    // 3. Valid file path persists to local.toml, updates DynamicMihomoKernel, and publishes snapshots.
    handle
        .bus()
        .set_mihomo_binary_path(Some(custom_bin.clone()))
        .await
        .expect("valid custom binary path must succeed");
    assert_eq!(handle.kernel().binary_path(), custom_bin);
    let snap = handle.snapshot();
    assert_eq!(
        snap.settings.local.mihomo_binary_path.as_ref(),
        Some(&custom_bin)
    );
    assert_eq!(
        snap.runtime.kernel_binary,
        MihomoBinaryResolution::Custom(custom_bin.clone())
    );

    let reloaded = ConfigManager::open(dir.path())
        .expect("reopen config")
        .load_local()
        .expect("load local");
    assert_eq!(reloaded.mihomo_binary_path.as_ref(), Some(&custom_bin));

    // 4. Resetting with None clears local.toml and reverts runtime resolution to auto-detect.
    handle
        .bus()
        .set_mihomo_binary_path(None)
        .await
        .expect("resetting binary path to auto-detect must succeed");
    let snap_after = handle.snapshot();
    assert!(snap_after.settings.local.mihomo_binary_path.is_none());
    assert_ne!(
        snap_after.runtime.kernel_binary,
        MihomoBinaryResolution::Custom(custom_bin.clone()),
        "resetting to auto-detect must no longer resolve to cleared custom path"
    );
    assert_ne!(
        handle.kernel().binary_path(),
        custom_bin,
        "DynamicMihomoKernel must no longer retain cleared custom path"
    );

    let reloaded_after = ConfigManager::open(dir.path())
        .expect("reopen config")
        .load_local()
        .expect("load local");
    assert!(reloaded_after.mihomo_binary_path.is_none());

    handle.shutdown().await.unwrap();
}

/// Configurable mock `verve-service` IPC client for testing remote startup crashes,
/// already-running kernel adoption, and service-mode crash watchdog recovery.
struct StatefulMockServiceIpc {
    state: Mutex<RemoteKernelStatus>,
    stderr: Mutex<Vec<String>>,
    exit_immediately_on_start: AtomicBool,
    next_pid: AtomicUsize,
}

impl StatefulMockServiceIpc {
    fn new(initial: RemoteKernelStatus, stderr: Vec<String>) -> Self {
        Self {
            state: Mutex::new(initial),
            stderr: Mutex::new(stderr),
            exit_immediately_on_start: AtomicBool::new(false),
            next_pid: AtomicUsize::new(51_756),
        }
    }

    fn crash_remote(&self, stderr_lines: Vec<String>) {
        let mut guard = self.state.lock().unwrap();
        guard.running = false;
        guard.pid = None;
        *self.stderr.lock().unwrap() = stderr_lines;
    }
}

impl ServiceIpcClient for StatefulMockServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.state.lock().unwrap();
            if guard.running {
                return Err(KernelError::AlreadyRunning {
                    pid: guard.pid.unwrap_or(0),
                });
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
            if self.exit_immediately_on_start.load(Ordering::SeqCst) {
                guard.running = false;
                guard.pid = None;
            } else {
                guard.running = true;
                guard.pid = Some(pid);
                guard.ctrl_endpoint = Some(ctrl_endpoint.to_owned());
            }
            Ok(pid)
        })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let mut guard = self.state.lock().unwrap();
            if !guard.running {
                return Err(KernelError::NotRunning);
            }
            guard.running = false;
            guard.pid = None;
            Ok(())
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.state.lock().unwrap().clone()) })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let guard = self.stderr.lock().unwrap();
            let skip = guard.len().saturating_sub(max_lines);
            Ok(guard.iter().skip(skip).cloned().collect())
        })
    }
}

#[tokio::test]
async fn service_mode_startup_crash_clears_stale_pid_and_allows_mode_switch_and_restart() {
    let dir = tempfile::TempDir::new().unwrap();
    let fake_bin = dir.path().join("fake-mihomo");
    std::fs::write(&fake_bin, b"stub").unwrap();

    let cm = ConfigManager::open(dir.path()).unwrap();
    let mut local = cm.load_local().unwrap();
    local.service_mode_enabled = true;
    local.mihomo_binary_path = Some(fake_bin.clone());
    cm.save_local(&local).unwrap();

    let ipc = Arc::new(StatefulMockServiceIpc::new(
        RemoteKernelStatus::default(),
        vec!["level=error msg=\"can't initial GeoIP\"".into()],
    ));
    ipc.exit_immediately_on_start.store(true, Ordering::SeqCst);

    let endpoint = ControlEndpoint::default_for_session("service-startup-crash");
    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle = AppCoordinator::spawn(
        cm,
        CompilerPipeline::default(),
        supervisor,
        kernel,
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            startup_timeout: Duration::from_secs(5),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile(
            "main",
            "Main",
            "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile("main").await.unwrap();

    // 1. Remote process exits immediately during startup: must fail fast with remote output
    //    (NOT hang until startup_timeout and NOT leave stale PID 51756 cached).
    let started_at = Instant::now();
    let err = handle
        .bus()
        .start_kernel()
        .await
        .expect_err("immediately-exiting service kernel must fail startup");
    assert!(
        started_at.elapsed() < Duration::from_secs(2),
        "startup crash must be detected via remote status refresh without waiting for full timeout"
    );
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("can't initial GeoIP"),
        "expected remote output tail in startup error, got: {err_msg}"
    );
    assert!(!handle.snapshot().runtime.kernel_running);
    assert_eq!(handle.snapshot().runtime.kernel_pid, None);

    // 2. Switching service mode off must succeed cleanly without NotRunning error.
    handle
        .bus()
        .set_service_mode(false)
        .await
        .expect("disabling service mode after remote startup crash must succeed");
    assert!(!handle.snapshot().settings.local.service_mode_enabled);

    // 3. Re-enabling service mode and starting after the remote binary succeeds must work
    //    without returning a stale `AlreadyRunning (pid 51756)`.
    ipc.exit_immediately_on_start.store(false, Ordering::SeqCst);
    handle.bus().set_service_mode(true).await.unwrap();
    let pid = handle
        .bus()
        .start_kernel()
        .await
        .expect("subsequent start_kernel must succeed without stale AlreadyRunning error");
    assert_eq!(pid, 51_757);
    assert!(handle.snapshot().runtime.kernel_running);
    assert_eq!(handle.snapshot().runtime.kernel_pid, Some(51_757));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_switch_after_remote_exit_drops_stale_revision_and_preserves_proxy_readback() {
    let temp = tempfile::tempdir().unwrap();
    let cm = ConfigManager::open(temp.path()).unwrap();
    let mut local = cm.load_local().unwrap();
    local.service_mode_enabled = true;
    cm.save_local(&local).unwrap();
    let ipc = Arc::new(StatefulMockServiceIpc::new(
        RemoteKernelStatus::default(),
        Vec::new(),
    ));
    let proxy = InMemorySystemProxyBackend::default();
    let endpoint = ControlEndpoint::default_for_session("service-switch-revision");
    let mut handle = AppCoordinator::spawn(
        cm,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            endpoint.as_str_lossy().into_owned(),
        )),
        Arc::new(ReliabilityMockKernel::new()),
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(create_dummy_file(temp.path(), "fake-mihomo", b"fake")),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(proxy.clone())),
            // The mode switch must observe the exit before the watchdog can handle it.
            kernel_watchdog_interval: Duration::from_secs(3600),
            ..Default::default()
        },
    )
    .unwrap();

    let bus = handle.bus();
    bus.import_local_profile(
        "main",
        "Main",
        "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
        None,
    )
    .await
    .unwrap();
    bus.activate_profile("main").await.unwrap();
    bus.start_kernel().await.unwrap();
    bus.set_system_proxy(true).await.unwrap();
    let report = bus
        .save_override_content(
            verve_core::OverrideTarget::ProfileMerge("main".into()),
            "proxies: [broken: yaml: :\n",
        )
        .await
        .unwrap();
    assert!(!report.diagnostics.is_empty());
    assert!(
        handle
            .snapshot()
            .runtime
            .running_previous_revision
            .is_some()
    );
    assert!(handle.snapshot().runtime.system_proxy_enabled);

    ipc.crash_remote(Vec::new());
    bus.set_service_mode(false).await.unwrap();
    let snapshot = handle.snapshot();
    assert!(!snapshot.runtime.kernel_running);
    assert_eq!(snapshot.runtime.kernel_pid, None);
    assert_eq!(snapshot.runtime.running_previous_revision, None);
    assert!(snapshot.runtime.system_proxy_enabled);
    assert!(proxy.snapshot().enable);
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_mode_adopts_preexisting_live_kernel_and_watchdog_detects_remote_crash() {
    let dir = tempfile::TempDir::new().unwrap();
    let fake_bin = dir.path().join("fake-mihomo");
    std::fs::write(&fake_bin, b"stub").unwrap();

    let cm = ConfigManager::open(dir.path()).unwrap();
    let mut local = cm.load_local().unwrap();
    local.service_mode_enabled = true;
    local.mihomo_binary_path = Some(fake_bin.clone());
    cm.save_local(&local).unwrap();

    let endpoint = ControlEndpoint::default_for_session("service-adopt-watchdog");
    let ipc = Arc::new(StatefulMockServiceIpc::new(
        RemoteKernelStatus {
            running: true,
            pid: Some(7788),
            ctrl_endpoint: Some(endpoint.as_str_lossy().into_owned()),
        },
        Vec::new(),
    ));
    let sysproxy_backend = Arc::new(InMemorySystemProxyBackend::default());

    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        endpoint.as_str_lossy().into_owned(),
    ));
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle = AppCoordinator::spawn(
        cm,
        CompilerPipeline::default(),
        supervisor,
        kernel,
        CoordinatorConfig {
            control_endpoint: endpoint,
            kernel_binary_path: Some(fake_bin),
            kernel_watchdog_interval: Duration::from_millis(40),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(sysproxy_backend.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    // RuntimeSlice initially shows stopped, while verve-service already has live PID 7788.
    assert!(!handle.snapshot().runtime.kernel_running);

    // Calling start_kernel must adopt the live remote kernel instead of failing AlreadyRunning.
    let adopted_pid = handle
        .bus()
        .start_kernel()
        .await
        .expect("start_kernel must adopt live service-supervised kernel");
    assert_eq!(adopted_pid, 7788);
    assert!(handle.snapshot().runtime.kernel_running);
    assert_eq!(handle.snapshot().runtime.kernel_pid, Some(7788));

    // Enable system proxy, then simulate an unexpected remote crash in verve-service.
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(sysproxy_backend.get_current().unwrap().enable);

    ipc.crash_remote(vec!["panic: remote mihomo crashed".into()]);

    let deadline = Instant::now() + Duration::from_secs(3);
    while handle.snapshot().runtime.kernel_running && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let snap = handle.snapshot();
    assert!(
        !snap.runtime.kernel_running,
        "service-mode crash watchdog must detect remote kernel exit"
    );
    assert_eq!(snap.runtime.kernel_pid, None);
    assert!(
        !sysproxy_backend.get_current().unwrap().enable,
        "service-mode crash watchdog must disable OS system proxy on remote crash"
    );
    assert!(
        snap.runtime
            .last_error
            .as_deref()
            .is_some_and(|msg| msg.contains("remote mihomo crashed")),
        "expected remote crash output in last_error, got: {:?}",
        snap.runtime.last_error
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn running_previous_revision_tracks_rollback_and_clears_on_apply_or_restart() {
    let temp = tempfile::tempdir().unwrap();
    let cm = ConfigManager::open(temp.path()).unwrap();
    let mut local = cm.load_local().unwrap();
    local.service_mode_enabled = true;
    cm.save_local(&local).unwrap();

    let dummy_bin = create_dummy_file(temp.path(), "mihomo-fake.exe", b"fake");

    let ipc = Arc::new(InstantMockServiceIpc::new());
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let (fetch_started_tx, _fetch_started_rx) = watch::channel(false);
    let (_fetch_gate_tx, fetch_gate_rx) = watch::channel(true);
    let fetcher = Arc::new(GatedDetailedFetcher {
        started: fetch_started_tx,
        release: fetch_gate_rx,
        response: Mutex::new(Ok(FetchedSubscriptionDetails {
            subscription: FetchedSubscription {
                raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: good-v1, type: ss, server: a.example, port: 443 }\nrules:\n  - MATCH,DIRECT\n".into(),
                suggested_name: Some("Sub".into()),
                usage: None,
            },
            update_interval_mins: None,
            web_page_url: None,
            not_modified: false,
            etag: None,
            last_modified: None,
            redirect_hops: 0,
        })),
    });

    let mut handle = AppCoordinator::spawn(
        cm,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://prev-rev-test",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("prev-rev-test"),
            kernel_binary_path: Some(dummy_bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let entry = handle
        .bus()
        .import_remote_profile("https://sub.example.com/v1.yaml", Some("Sub".into()))
        .await
        .expect("import v1");
    handle.bus().activate_profile(&entry.id).await.unwrap();
    handle.bus().start_kernel().await.unwrap();

    assert_eq!(handle.snapshot().runtime.running_previous_revision, None);

    // 1. Live reload failure rolls back to last_known_good.yaml and populates running_previous_revision.
    *fetcher.response.lock().unwrap() = Ok(FetchedSubscriptionDetails {
        subscription: FetchedSubscription {
            raw_yaml: "mixed-port: 7897\nproxies:\n  - { name: v2-node, type: ss, server: b.example, port: 443 }\nrules:\n  - MATCH,DIRECT\n".into(),
            suggested_name: Some("Sub".into()),
            usage: None,
        },
        update_interval_mins: None,
        web_page_url: None,
        not_modified: false,
        etag: None,
        last_modified: None,
        redirect_hops: 0,
    });
    kernel.state.fail_next_reload.store(true, Ordering::SeqCst);
    let err = handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect_err("failed refresh reload must return Err");
    assert!(matches!(err, CoreError::Kernel(_)));
    assert!(
        handle
            .snapshot()
            .runtime
            .running_previous_revision
            .as_deref()
            .is_some_and(|msg| msg.contains("simulated kernel reload failure")),
        "expected reload failure reason in running_previous_revision, got: {:?}",
        handle.snapshot().runtime.running_previous_revision
    );

    // 2. Next successful apply clears running_previous_revision.
    handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect("subsequent refresh should succeed");
    assert_eq!(handle.snapshot().runtime.running_previous_revision, None);

    // 3. Failed compile during live override save populates running_previous_revision.
    let report = handle
        .bus()
        .save_override_content(
            verve_core::OverrideTarget::ProfileMerge(entry.id.clone()),
            "proxies: [broken: yaml: :\n",
        )
        .await
        .expect("save_override_content returns diagnostic report");
    assert!(!report.diagnostics.is_empty());
    assert!(
        handle
            .snapshot()
            .runtime
            .running_previous_revision
            .is_some(),
        "expected compile failure while running to set running_previous_revision"
    );

    // 4. Stopping the kernel clears running_previous_revision.
    handle.bus().stop_kernel().await.unwrap();
    assert_eq!(handle.snapshot().runtime.running_previous_revision, None);

    handle.shutdown().await.unwrap();
}

#[derive(Default)]
struct NetworkProbe(AtomicUsize, AtomicUsize);
impl verve_sys::NetworkIdentityBackend for NetworkProbe {
    fn current_network(&self) -> verve_sys::NetworkIdentity {
        use verve_sys::{LocalNetworkId, NetworkIdentity, NetworkInterfaceKind};
        self.1.fetch_add(1, Ordering::SeqCst);
        match self.0.load(Ordering::SeqCst) {
            0 => NetworkIdentity::Offline,
            1 => NetworkIdentity::Ambiguous,
            2 => NetworkIdentity::Unavailable,
            n => NetworkIdentity::Connected {
                id: LocalNetworkId::from_u128(n as u128).unwrap(),
                kind: NetworkInterfaceKind::Wifi,
            },
        }
    }
}

#[tokio::test]
async fn network_binding_checks_identity_restores_and_respects_manual_activation() {
    let dir = tempfile::tempdir().unwrap();
    let events = OsEventBus::default();
    let probe = Arc::new(NetworkProbe::default());
    let start = || {
        AppCoordinator::spawn(
            ConfigManager::open(dir.path()).unwrap(),
            CompilerPipeline::default(),
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::new(InstantMockServiceIpc::new()),
                "mihomo",
                "pipe://network-binding",
            )),
            Arc::new(ReliabilityMockKernel::new()),
            CoordinatorConfig {
                network_identity_backend: Some(probe.clone()),
                os_events: Some(events.clone()),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let mut handle = start();
    let network = |n| probe.0.store(n, Ordering::SeqCst);
    let bus = handle.bus();
    for id in ["home", "work", "base"] {
        bus.import_local_profile(id, id, "rules:\n  - MATCH,DIRECT\n", None)
            .await
            .unwrap();
    }
    bus.activate_profile("base").await.unwrap();
    assert_eq!(probe.1.load(Ordering::SeqCst), 0);
    network(3);
    let review = bus.review_network().await.unwrap();
    network(4);
    assert!(matches!(
        bus.bind_network(review.clone(), Some("home".into())).await,
        Err(CoreError::PreviewExpired)
    ));
    network(3);
    assert!(matches!(
        bus.bind_network(review.clone(), Some("missing".into()))
            .await,
        Err(CoreError::ProfileNotFound(_))
    ));
    bus.bind_network(review.clone(), Some("home".into()))
        .await
        .unwrap();
    assert!(matches!(
        bus.bind_network(review, None).await,
        Err(CoreError::PreviewExpired)
    ));
    let active = |id: &str| handle.snapshot().profiles.active_profile_id.as_deref() == Some(id);
    assert!(wait_until(|| active("home")).await);
    network(4);
    bus.bind_network(bus.review_network().await.unwrap(), Some("work".into()))
        .await
        .unwrap();
    assert!(wait_until(|| active("work")).await);
    for n in [0, 1, 2] {
        network(n);
        let before = probe.1.load(Ordering::SeqCst);
        events.emit(OsEvent::NetworkChanged);
        assert!(wait_until(|| probe.1.load(Ordering::SeqCst) > before).await);
        assert!(active("work"));
    }
    network(5);
    events.emit(OsEvent::NetworkChanged);
    assert!(wait_until(|| active("base")).await);
    network(4);
    let before = probe.1.load(Ordering::SeqCst);
    events.emit(OsEvent::NetworkChanged);
    assert!(wait_until(|| probe.1.load(Ordering::SeqCst) > before).await);
    events.emit_suspend();
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(active("base"));
    network(3);
    events.emit(OsEvent::WakeUp);
    for _ in 0..8 {
        events.emit(OsEvent::NetworkChanged);
    }
    assert!(wait_until(|| active("home")).await);
    bus.activate_profile("base").await.unwrap();
    let before = probe.1.load(Ordering::SeqCst);
    events.emit(OsEvent::WakeUp);
    assert!(wait_until(|| probe.1.load(Ordering::SeqCst) >= before + 2).await);
    assert!(active("base"));
    handle.shutdown().await.unwrap();
    let mut handle = start();
    assert!(
        wait_until(|| handle.snapshot().profiles.active_profile_id.as_deref() == Some("home"))
            .await
    );
    let bus = handle.bus();
    let review = bus.review_network().await.unwrap();
    assert_eq!(review.profile_id(), Some("home"));
    assert_eq!(
        bus.bind_network(review, None).await.unwrap().profile_id(),
        None
    );
    bus.delete_profile("work").await.unwrap();
    network(4);
    assert_eq!(bus.review_network().await.unwrap().profile_id(), None);
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn pac_guard_switch_shutdown_and_local_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let original = verve_sys::SystemProxyState {
        auto_detect: true,
        auto_config_url: Some("http://corp/original.pac".into()),
        ..Default::default()
    };
    let backend = InMemorySystemProxyBackend::new_detailed(original.clone());
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "pac-switch",
        Arc::new(ReliabilityMockKernel::new()),
        &backend,
    )
    .await;
    let url = verve_config::PacUrl::try_from("https://example.org/proxy.pac".to_owned()).unwrap();
    handle
        .bus()
        .set_system_proxy_pac(Some(url.clone()))
        .await
        .unwrap();
    assert_eq!(backend.detailed_snapshot(), original);
    assert_eq!(
        ConfigManager::open(dir.path())
            .unwrap()
            .load_local()
            .unwrap()
            .system_proxy_pac_url
            .as_ref(),
        Some(&url)
    );
    handle.bus().start_kernel().await.unwrap();
    handle.bus().set_system_proxy(true).await.unwrap();
    assert!(backend.detailed_snapshot().matches_pac(url.as_str()));
    assert!(handle.snapshot().runtime.system_proxy_enabled);
    backend.apply_detailed(&original).unwrap();
    assert!(wait_until(|| backend.detailed_snapshot().matches_pac(url.as_str())).await);
    handle.bus().set_system_proxy_pac(None).await.unwrap();
    assert!(backend.snapshot().enable && !backend.detailed_snapshot().has_active_pac());
    handle
        .bus()
        .set_system_proxy_pac(Some(url.clone()))
        .await
        .unwrap();
    handle.bus().set_system_proxy(false).await.unwrap();
    assert_eq!(backend.detailed_snapshot(), original);
    handle.bus().set_system_proxy(true).await.unwrap();
    handle.shutdown().await.unwrap();
    assert_eq!(backend.detailed_snapshot(), original);
}
