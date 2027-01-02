//! Wave 2 headless integration tests covering coordinator lifecycle, power/wake/network recovery,
//! service policy drift, StateStore startup recovery, proxy/delay/auto-close hardening,
//! subscription/profile races, and client import edge cases.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, ProfileSource, SyncableConfig};
use verve_core::{
    AppCoordinator, ClientImportNote, CoordinatorConfig, CoreError, FetchOptions,
    FetchedSubscription, FetchedSubscriptionDetails, ImportClient, SubscriptionFetcher,
    read_client_import_plan,
};
use verve_kernel::{
    ConfigDiagnostic, ConnectionInfo, ControlEndpoint, DaemonIpcSupervisor,
    DirectProcessSupervisor, KernelCapabilities, KernelError, KernelSupervisor, ProviderKind,
    ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode, ProxyTopology,
    RemoteKernelStatus, RemoteServiceInfo, RemoteServicePolicy, RuleSnapshot, ServiceIpcClient,
    StagedRuntimePaths, TelemetryEvent, TelemetryKind, TelemetryStream,
};
use verve_protocol::{PROTOCOL_VERSION, default_feature_flags};
use verve_sys::{InMemorySystemProxyBackend, OsEvent, OsEventBus, SystemProxyBackend};

struct Wave2MockState {
    topology: Mutex<ProxyTopology>,
    fetch_proxies_empty_first: AtomicBool,
    fetch_proxies_calls: AtomicUsize,
    version_ok: AtomicBool,
    patch_calls: AtomicUsize,
    flush_dns_calls: AtomicUsize,
    flush_fakeip_calls: AtomicUsize,
    closed_connections: Mutex<Vec<Option<String>>>,
    active_connections: Mutex<Vec<ConnectionInfo>>,
    group_delay_calls: Mutex<Vec<(String, String)>>,
    node_delay_results: Mutex<HashMap<String, Result<u16, String>>>,
    selected: Mutex<Vec<(String, String)>>,
    support_group_delay: AtomicBool,
    support_connections_stream: AtomicBool,
}

impl Default for Wave2MockState {
    fn default() -> Self {
        let mut nodes = BTreeMap::new();
        for name in ["hk-1", "jp-1", "sg-1"] {
            nodes.insert(
                name.to_owned(),
                ProxyNode {
                    name: name.to_owned(),
                    protocol: "ss".into(),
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
            groups: vec![
                ProxyGroup {
                    name: "Proxy".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("hk-1".into()),
                    fixed: None,
                    all: vec!["Auto".into(), "hk-1".into(), "jp-1".into(), "DIRECT".into()],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Auto".into(),
                    kind: ProxyGroupKind::UrlTest,
                    now: Some("sg-1".into()),
                    fixed: None,
                    all: vec!["sg-1".into(), "hk-1".into()],
                    hidden: false,
                    test_url: Some("https://cp.cloudflare.com/generate_204".into()),
                },
                ProxyGroup {
                    name: "GLOBAL".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("Proxy".into()),
                    fixed: None,
                    all: vec!["Proxy".into(), "DIRECT".into()],
                    hidden: false,
                    test_url: None,
                },
            ],
            nodes,
        };
        Self {
            topology: Mutex::new(topology),
            fetch_proxies_empty_first: AtomicBool::new(false),
            fetch_proxies_calls: AtomicUsize::new(0),
            version_ok: AtomicBool::new(true),
            patch_calls: AtomicUsize::new(0),
            flush_dns_calls: AtomicUsize::new(0),
            flush_fakeip_calls: AtomicUsize::new(0),
            closed_connections: Mutex::new(Vec::new()),
            active_connections: Mutex::new(Vec::new()),
            group_delay_calls: Mutex::new(Vec::new()),
            node_delay_results: Mutex::new(HashMap::new()),
            selected: Mutex::new(Vec::new()),
            support_group_delay: AtomicBool::new(true),
            support_connections_stream: AtomicBool::new(true),
        }
    }
}

#[derive(Default)]
struct Wave2MockKernel {
    state: Arc<Wave2MockState>,
}

impl Wave2MockKernel {
    fn new() -> Self {
        Self::default()
    }
}

impl ProxyKernel for Wave2MockKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    fn set_secret(&self, _secret: Option<String>) {}

    fn set_endpoint(&self, _endpoint: ControlEndpoint) {}

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        if self.state.version_ok.load(Ordering::SeqCst) {
            Ok(Some("1.19.0".into()))
        } else {
            Err(KernelError::Protocol("control plane unreachable".into()))
        }
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn patch_config(&self, _patch: &serde_json::Value) -> Result<(), KernelError> {
        self.state.patch_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let call = self
            .state
            .fetch_proxies_calls
            .fetch_add(1, Ordering::SeqCst);
        if call == 0 && self.state.fetch_proxies_empty_first.load(Ordering::SeqCst) {
            return Ok(ProxyTopology::default());
        }
        Ok(self.state.topology.lock().unwrap().clone())
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        self.state
            .selected
            .lock()
            .unwrap()
            .push((group.to_owned(), name.to_owned()));
        let mut topo = self.state.topology.lock().unwrap();
        if let Some(g) = topo.groups.iter_mut().find(|g| g.name == group) {
            g.now = Some(name.to_owned());
            if matches!(
                g.kind,
                ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::Smart
            ) {
                g.fixed = Some(name.to_owned());
            }
        }
        Ok(())
    }

    async fn test_delay(
        &self,
        name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        match self.state.node_delay_results.lock().unwrap().get(name) {
            Some(Ok(ms)) => Ok(*ms),
            Some(Err(msg)) => Err(KernelError::Protocol(msg.clone())),
            None => Ok(25),
        }
    }

    async fn test_group_delay(
        &self,
        group: &str,
        url: &str,
        _timeout: Duration,
    ) -> Result<BTreeMap<String, u16>, KernelError> {
        if !self.state.support_group_delay.load(Ordering::SeqCst) {
            return Err(KernelError::Unsupported("not supported"));
        }
        self.state
            .group_delay_calls
            .lock()
            .unwrap()
            .push((group.to_owned(), url.to_owned()));
        let mut out = BTreeMap::new();
        out.insert("sg-1".into(), 0); // 0ms alive delay must be clamped to 1ms
        out.insert("hk-1".into(), 42);
        Ok(out)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot::default())
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        // Simulate Mihomo rebuilding provider nodes and resetting group selection to default.
        let mut topo = self.state.topology.lock().unwrap();
        if let Some(g) = topo.groups.iter_mut().find(|g| g.name == "Proxy") {
            g.now = Some("hk-1".into());
        }
        Ok(())
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        self.state
            .closed_connections
            .lock()
            .unwrap()
            .push(id.map(str::to_owned));
        Ok(())
    }

    async fn flush_dns_cache(&self) -> Result<(), KernelError> {
        self.state.flush_dns_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn flush_fakeip_cache(&self) -> Result<(), KernelError> {
        self.state.flush_fakeip_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        if kind == TelemetryKind::Connections
            && self.state.support_connections_stream.load(Ordering::SeqCst)
        {
            let conns = self.state.active_connections.lock().unwrap().clone();
            let stream = futures_util::stream::once(async move {
                Ok(TelemetryEvent::Connections {
                    connections: conns,
                    upload_total: 0,
                    download_total: 0,
                })
            });
            return Ok(Box::pin(stream));
        }
        Err(KernelError::Unsupported("not supported"))
    }
}

struct PolicyMockIpc {
    policy: Mutex<Option<RemoteServicePolicy>>,
    running: AtomicBool,
    stage_dir: PathBuf,
    staged_yamls: Mutex<Vec<String>>,
}

impl PolicyMockIpc {
    fn new(policy: Option<RemoteServicePolicy>, stage_dir: PathBuf) -> Self {
        Self {
            policy: Mutex::new(policy),
            running: AtomicBool::new(false),
            stage_dir,
            staged_yamls: Mutex::new(Vec::new()),
        }
    }
}

impl ServiceIpcClient for PolicyMockIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async {
            self.running.store(true, Ordering::SeqCst);
            Ok(4321)
        })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async {
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteKernelStatus {
                running,
                pid: running.then_some(4321),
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

    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        _work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        Box::pin(async move {
            let yaml = std::fs::read_to_string(config_path).unwrap_or_default();
            self.staged_yamls.lock().unwrap().push(yaml);
            let staged_cfg = self
                .stage_dir
                .join(config_path.file_name().unwrap_or_default());
            Ok(Some(StagedRuntimePaths {
                config_path: staged_cfg,
                work_dir: self.stage_dir.clone(),
            }))
        })
    }

    fn restart_remote<'a>(
        &'a self,
        _config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async {
            self.running.store(true, Ordering::SeqCst);
            Ok(4322)
        })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async {
            let status = self.query_remote_status().await?;
            Ok(RemoteServiceInfo {
                status,
                protocol_version: Some(PROTOCOL_VERSION),
                service_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                supports_stage_runtime: true,
                supports_graceful_stop: true,
                feature_flags: default_feature_flags(),
                last_exit_reason: None,
                restart_count: 0,
                staged_config_path: None,
                policy: self.policy.lock().unwrap().clone(),
            })
        })
    }
}

fn make_conn(id: &str, chains: &[&str]) -> ConnectionInfo {
    ConnectionInfo {
        id: id.into(),
        network: "tcp".into(),
        conn_type: "HTTP".into(),
        source_ip: "127.0.0.1".into(),
        source_port: "50000".into(),
        destination_ip: Some("1.1.1.1".into()),
        destination_port: Some(443),
        host: "example.com".into(),
        process: String::new(),
        process_path: String::new(),
        sniff_host: String::new(),
        rule: "MATCH".into(),
        rule_payload: String::new(),
        chains: chains.iter().map(|s| (*s).to_owned()).collect(),
        upload_bytes: 100,
        download_bytes: 200,
        upload_bps: 0,
        download_bps: 0,
        start_unix_ms: 0,
    }
}

#[tokio::test]
async fn startup_recovers_corrupt_state_db_and_publishes_store_notice() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    // Corrupt `state.db` with non-SQLite garbage bytes before coordinator boot.
    std::fs::write(
        cfg_mgr.state_db_path(),
        b"this is definitely not a sqlite db!",
    )
    .unwrap();

    let kernel = Arc::new(Wave2MockKernel::new());
    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        kernel,
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("corrupt-state-db"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("corrupt state.db must recover cleanly instead of crashing startup");

    let notices = handle.snapshot().settings.store_notices.clone();
    assert!(
        notices.iter().any(|n| n.file.contains("state.db")),
        "expected state.db recovery notice in {notices:?}"
    );
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn group_scoped_auto_close_builtin_delay_skip_group_delay_0ms_clamp_and_provider_replay() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let kernel = Arc::new(Wave2MockKernel::new());
    *kernel.state.active_connections.lock().unwrap() = vec![
        make_conn("conn-proxy", &["hk-1", "Proxy"]),
        make_conn("conn-direct", &["DIRECT"]),
        make_conn("conn-other", &["sg-1", "OtherGroup"]),
    ];

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-proxies"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Import and activate a profile so proxy_selections are persisted per active_profile_id.
    let profile = handle
        .bus()
        .import_local_profile(
            "p-proxies",
            "Proxies Test",
            "proxies:\n  - { name: hk-1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile(&profile.id).await.unwrap();

    // Enable auto_close_connections via kernel settings.
    handle
        .bus()
        .update_kernel_settings(
            "info",
            true,
            true,
            "http://www.gstatic.com/generate_204",
            3000,
        )
        .await
        .unwrap();
    handle.bus().refresh_proxies().await.unwrap();

    // 1. Selecting a node in `Proxy` closes ONLY `conn-proxy`, leaving DIRECT & OtherGroup open.
    handle.bus().select_proxy("Proxy", "jp-1").await.unwrap();
    let closed = kernel.state.closed_connections.lock().unwrap().clone();
    assert_eq!(closed, vec![Some("conn-proxy".to_owned())]);

    // 2. Selecting a node on URLTest group `Auto` is permitted and sets `fixed`.
    handle.bus().select_proxy("Auto", "hk-1").await.unwrap();
    let auto_group = handle
        .snapshot()
        .proxies
        .groups
        .iter()
        .find(|g| g.name == "Auto")
        .cloned()
        .unwrap();
    assert_eq!(auto_group.fixed.as_deref(), Some("hk-1"));

    // 3. Single-node TestDelay rejects built-in proxy names (DIRECT/REJECT/REJECT-DROP/PASS/COMPATIBLE).
    for builtin in ["DIRECT", "REJECT", "REJECT-DROP", "PASS", "COMPATIBLE"] {
        let err = handle
            .bus()
            .test_delay(
                builtin,
                "http://www.gstatic.com/generate_204",
                Duration::from_secs(2),
            )
            .await
            .expect_err("built-in proxy delay test must be rejected");
        assert!(
            matches!(err, CoreError::InvalidInput(_)),
            "{builtin}: {err}"
        );
    }

    // 4. TestGroupDelay on URLTest group `Auto` uses kernel.test_group_delay() and clamps 0ms -> 1ms.
    let res = handle
        .bus()
        .test_group_delay(
            "Auto",
            "http://www.gstatic.com/generate_204",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(
        res.get("sg-1"),
        Some(&Some(1)),
        "0ms alive delay clamped to 1ms"
    );
    assert_eq!(res.get("hk-1"), Some(&Some(42)));
    assert!(
        kernel
            .state
            .group_delay_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(g, _)| g == "Auto")
    );

    // 5. UpdateProvider replays saved selections (`Proxy -> jp-1`) after topology refresh.
    kernel.state.selected.lock().unwrap().clear();
    handle
        .bus()
        .update_provider(ProviderKind::Proxy, "sub-provider")
        .await
        .unwrap();
    let replayed = kernel.state.selected.lock().unwrap().clone();
    assert!(
        replayed.iter().any(|(g, n)| g == "Proxy" && n == "jp-1"),
        "expected saved selection replay after UpdateProvider, got {replayed:?}"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_ending_is_idempotent_and_notifies_os_bus_and_wake_does_not_tamper_sysproxy() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let kernel = Arc::new(Wave2MockKernel::new());
    let sysproxy = Arc::new(InMemorySystemProxyBackend::default());
    let os_events = OsEventBus::default();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-power"),
            system_proxy_backend: Some(Arc::clone(&sysproxy) as Arc<dyn SystemProxyBackend>),
            os_events: Some(os_events.clone()),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Emit Suspend -> WakeUp + burst of NetworkChanged events.
    os_events.emit_suspend();
    os_events.emit(OsEvent::WakeUp);
    os_events.emit(OsEvent::NetworkChanged);
    os_events.emit(OsEvent::NetworkChanged);
    // Wait past the 250ms debounce window.
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(!handle.snapshot().runtime.sysproxy_guard_paused);

    // Emit duplicate SessionEnding events; must be idempotent and leave coordinator cleanly shut down.
    os_events.emit(OsEvent::SessionEnding);
    os_events.emit(OsEvent::SessionEnding);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!handle.snapshot().runtime.kernel_running);

    // SessionEnding already exited the coordinator event loop cleanly.
    let _ = handle.shutdown().await;
}

#[tokio::test]
async fn wake_and_network_change_preserve_fakeip_and_cooldown_coalesces_network_bursts() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let fake_bin = dir.path().join("mihomo.exe");
    std::fs::write(&fake_bin, b"fake-mihomo-binary").unwrap();

    let stage_dir = dir.path().join("staged");
    std::fs::create_dir_all(&stage_dir).unwrap();
    let ipc = Arc::new(PolicyMockIpc::new(None, stage_dir));
    let kernel = Arc::new(Wave2MockKernel::new());
    let os_events = OsEventBus::default();

    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://wave2-net-cooldown",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-net-cooldown"),
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            os_events: Some(os_events.clone()),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let profile = handle
        .bus()
        .import_local_profile(
            "net-local",
            "Net Local",
            "proxies:\n  - { name: hk-1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile(&profile.id).await.unwrap();
    handle.bus().start_kernel().await.unwrap();

    // An adapter disappearing during sleep is not a wake signal.
    os_events.emit_suspend();
    os_events.emit(OsEvent::NetworkChanged);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(kernel.state.flush_dns_calls.load(Ordering::SeqCst), 0);
    assert!(kernel.state.closed_connections.lock().unwrap().is_empty());

    // Queued suspend notifications cannot undo a later wake.
    os_events.emit_suspend();
    os_events.emit(OsEvent::WakeUp);
    os_events.emit(OsEvent::NetworkChanged);
    tokio::time::timeout(Duration::from_secs(3), async {
        while kernel.state.flush_dns_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    kernel.state.flush_dns_calls.store(0, Ordering::SeqCst);
    kernel.state.closed_connections.lock().unwrap().clear();

    // 1. First genuine NetworkChanged closes stale sockets and flushes regular DNS,
    //    but MUST NOT flush Fake-IP mappings.
    os_events.emit(OsEvent::NetworkChanged);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while kernel.state.flush_dns_calls.load(Ordering::SeqCst) < 1
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(kernel.state.flush_dns_calls.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.state.closed_connections.lock().unwrap().len(), 1);
    assert_eq!(
        kernel.state.flush_fakeip_calls.load(Ordering::SeqCst),
        0,
        "network_changed must not flush Fake-IP mappings automatically"
    );

    // 2. A second NetworkChanged inside the 5s recovery cooldown must be skipped.
    os_events.emit(OsEvent::NetworkChanged);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        kernel.state.flush_dns_calls.load(Ordering::SeqCst),
        1,
        "duplicate network_changed inside cooldown must not re-run recovery"
    );
    assert_eq!(kernel.state.closed_connections.lock().unwrap().len(), 1);
    assert_eq!(kernel.state.flush_fakeip_calls.load(Ordering::SeqCst), 0);

    // 3. WakeUp must NEVER be suppressed by the network_changed cooldown, and still preserves Fake-IP.
    os_events.emit(OsEvent::WakeUp);
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(2);
    while kernel.state.flush_dns_calls.load(Ordering::SeqCst) < 2
        && tokio::time::Instant::now() < deadline2
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(kernel.state.flush_dns_calls.load(Ordering::SeqCst), 2);
    assert_eq!(kernel.state.closed_connections.lock().unwrap().len(), 2);
    assert_eq!(
        kernel.state.flush_fakeip_calls.load(Ordering::SeqCst),
        0,
        "wake_up must not flush Fake-IP mappings automatically"
    );

    // 4. Manual FlushFakeIpCache command remains fully functional.
    handle.bus().flush_fakeip_cache().await.unwrap();
    assert_eq!(kernel.state.flush_fakeip_calls.load(Ordering::SeqCst), 1);

    // 5. Toggling `tcp-concurrent` hot-patches via `PATCH /configs` without a full reload.
    assert!(handle.snapshot().settings.syncable.tcp_concurrent);
    let patch_before = kernel.state.patch_calls.load(Ordering::SeqCst);
    handle.bus().set_tcp_concurrent(false).await.unwrap();
    assert!(!handle.snapshot().settings.syncable.tcp_concurrent);
    assert_eq!(
        kernel.state.patch_calls.load(Ordering::SeqCst),
        patch_before + 1,
        "set_tcp_concurrent must apply via zero-reload PATCH /configs"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_policy_drift_sets_service_needs_repair_and_service_mode_proxy_mode_restages() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let fake_bin = dir.path().join("mihomo.exe");
    std::fs::write(&fake_bin, b"fake-mihomo-binary").unwrap();

    // Policy trusts only a different directory -> binary path drifts from policy!
    let policy = RemoteServicePolicy {
        trusted_dirs: vec!["C:\\CompletelyDifferentTrustedDir".into()],
        allow_sha256: vec![],
        pinned_sha256_count: 0,
        runtime_dir: None,
    };
    let stage_dir = dir.path().join("staged");
    std::fs::create_dir_all(&stage_dir).unwrap();
    let ipc = Arc::new(PolicyMockIpc::new(Some(policy), stage_dir));
    let kernel = Arc::new(Wave2MockKernel::new());
    kernel
        .state
        .fetch_proxies_empty_first
        .store(true, Ordering::SeqCst);

    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://wave2-policy",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-policy"),
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Policy drift must proactively mark `service_needs_repair = true`.
    handle.bus().bootstrap_runtime().await.unwrap();
    let snap = handle.snapshot();
    assert!(
        snap.runtime.service_needs_repair,
        "untrusted binary directory must flag service_needs_repair"
    );

    // Import local profile, start kernel (wait_for_control_plane retries past empty first /proxies!),
    // then switch ProxyMode::Global and verify active.yaml + re-stage + GLOBAL proxy refresh.
    let profile = handle
        .bus()
        .import_local_profile(
            "local-1",
            "Local",
            "proxies:\n  - { name: hk-1, type: direct }\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile(&profile.id).await.unwrap();
    handle.bus().start_kernel().await.unwrap();
    assert!(
        kernel.state.fetch_proxies_calls.load(Ordering::SeqCst) >= 2,
        "wait_for_control_plane must retry when first /proxies is empty"
    );

    let staged_before = ipc.staged_yamls.lock().unwrap().len();
    handle
        .bus()
        .set_proxy_mode(ProxyMode::Global)
        .await
        .unwrap();
    let staged_after = ipc.staged_yamls.lock().unwrap().clone();
    assert!(
        staged_after.len() > staged_before,
        "Service Mode SetProxyMode must re-stage active.yaml"
    );
    assert!(
        staged_after.last().unwrap().contains("mode: global"),
        "re-staged active.yaml must contain updated mode: global"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn duplicate_remote_url_rejected_and_stale_refresh_dropped_on_url_change() {
    struct GatedFetcher {
        started: Arc<Notify>,
        release: Arc<Notify>,
        yaml: Mutex<String>,
    }

    impl SubscriptionFetcher for GatedFetcher {
        fn fetch<'a>(
            &'a self,
            _url: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>
        {
            let yaml = self.yaml.lock().unwrap().clone();
            Box::pin(async move {
                Ok(FetchedSubscription {
                    raw_yaml: yaml,
                    suggested_name: Some("Sub".into()),
                    usage: None,
                })
            })
        }

        fn fetch_detailed_with_options<'a>(
            &'a self,
            _url: &'a str,
            _options: &'a FetchOptions,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
        {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            let yaml = self.yaml.lock().unwrap().clone();
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(FetchedSubscriptionDetails {
                    subscription: FetchedSubscription {
                        raw_yaml: yaml,
                        suggested_name: Some("Sub".into()),
                        usage: None,
                    },
                    update_interval_mins: None,
                    web_page_url: None,
                    not_modified: false,
                    etag: None,
                    last_modified: None,
                    redirect_hops: 0,
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let profiles_dir = cfg_mgr.profiles_dir();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fetcher = Arc::new(GatedFetcher {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        yaml: Mutex::new(
            "proxies:\n  - { name: v1, type: direct }\nrules:\n  - MATCH,DIRECT\n".into(),
        ),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(Wave2MockKernel::new()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-dup-stale"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Allow initial import to finish immediately (and consume its `started` notification).
    release.notify_one();
    let entry = handle
        .bus()
        .import_remote_profile("https://sub.example.com/feed", Some("First".into()))
        .await
        .unwrap();
    started.notified().await;

    // Duplicate remote URL must be rejected cleanly.
    let dup_err = handle
        .bus()
        .import_remote_profile("https://sub.example.com/feed", Some("Second".into()))
        .await
        .expect_err("duplicate remote URL must be rejected");
    assert!(
        matches!(
            &dup_err,
            CoreError::DuplicateSubscription { profile_id, name }
                if profile_id == &entry.id && name == "First"
        ),
        "{dup_err}"
    );

    // Start refresh for URL #1, change profile URL to URL #2 while refresh is in-flight,
    // then release stale refresh #1 -> stale YAML must NOT overwrite the profile file!
    *fetcher.yaml.lock().unwrap() =
        "proxies:\n  - { name: stale-from-old-url, type: direct }\nrules:\n  - MATCH,DIRECT\n"
            .into();
    let bus = handle.bus().clone();
    let id = entry.id.clone();
    let refresh_task = tokio::spawn(async move { bus.refresh_profile(id).await });
    started.notified().await;

    handle
        .bus()
        .update_profile_meta(
            entry.id.clone(),
            "Renamed",
            Some("https://sub.example.com/new-feed".into()),
            None,
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();

    release.notify_one();
    let refresh_res = refresh_task.await.unwrap();
    assert!(
        refresh_res.is_err(),
        "stale refresh for superseded URL must be dropped"
    );
    let on_disk = std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    assert!(
        !on_disk.contains("stale-from-old-url"),
        "stale refresh overwrote profile YAML:\n{on_disk}"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn precheck_catches_busy_external_controller_and_allow_lan_widening() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(Wave2MockKernel::new()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("wave2-precheck"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            precheck_mixed_port: true,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Hold a local TCP port to simulate an occupied external controller address.
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port();
    let mut ec = handle
        .snapshot()
        .settings
        .syncable
        .external_controller
        .clone();
    ec.enabled = true;
    ec.listen_addr = format!("127.0.0.1:{busy_port}");
    ec.secret = "SecretControllerKey123".into();
    let err = handle
        .bus()
        .update_external_controller_settings(ec)
        .await
        .expect_err("busy external_controller port must be rejected by precheck");
    assert!(err.to_string().contains(&busy_port.to_string()), "{err}");

    handle.shutdown().await.unwrap();
}

#[test]
fn client_import_wave2_hardening_covers_invalid_yaml_dedup_providers_cvr_flclash_and_party() {
    let current = SyncableConfig::default();

    // 1. CVR portable (.config/PORTABLE) + v2.x chain + with_proxy + invalid cached YAML + within-source dedup + local provider note
    let cvr_root = tempfile::tempdir().unwrap();
    let cvr_cfg = cvr_root.path().join(".config");
    let cvr_profiles = cvr_cfg.join("profiles");
    std::fs::create_dir_all(&cvr_profiles).unwrap();
    std::fs::write(cvr_cfg.join("PORTABLE"), "").unwrap();
    std::fs::write(cvr_cfg.join("verge.yaml"), "language: en\n").unwrap();
    std::fs::write(
        cvr_cfg.join("profiles.yaml"),
        r#"current: p1
chain:
  - m1
items:
  - uid: m1
    type: merge
    name: Chain Merge
    file: m1.yaml
  - uid: p1
    type: remote
    name: BadCacheRemote
    url: https://example.com/sub1
    file: p1.yaml
    option:
      with_proxy: true
  - uid: p2
    type: remote
    name: DupRemote
    url: https://example.com/sub1
    file: p2.yaml
  - uid: p3
    type: local
    name: LocalWithProvider
    file: p3.yaml
"#,
    )
    .unwrap();
    std::fs::write(cvr_profiles.join("m1.yaml"), "tcp-concurrent: true\n").unwrap();
    std::fs::write(
        cvr_profiles.join("p1.yaml"),
        "<html><body><h1>Error: 502 Bad Gateway</h1></body></html>",
    )
    .unwrap();
    std::fs::write(
        cvr_profiles.join("p2.yaml"),
        "proxies:\n  - { name: a, type: direct }\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();
    std::fs::write(
        cvr_profiles.join("p3.yaml"),
        "proxies: []\nproxy-providers:\n  my_local:\n    type: file\n    path: ./nodes.yaml\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    assert_eq!(
        ImportClient::ClashVergeRev.resolve_data_dir(cvr_root.path()),
        Some(cvr_cfg.clone())
    );
    let cvr_plan = read_client_import_plan(
        ImportClient::ClashVergeRev,
        cvr_root.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan portable CVR");

    // Chain merge imported
    assert!(
        cvr_plan
            .global_merge
            .as_deref()
            .is_some_and(|m| m.contains("tcp-concurrent: true"))
    );
    // Deduped to 2 profiles (p1 kept with yaml=None due to HTML cache, p2 deduped, p3 kept)
    assert_eq!(cvr_plan.profiles.len(), 2);
    assert_eq!(cvr_plan.profiles[0].name, "BadCacheRemote");
    assert!(cvr_plan.profiles[0].yaml.is_none());
    assert!(matches!(
        cvr_plan.profiles[0].source,
        ProfileSource::Remote {
            use_proxy: true,
            ..
        }
    ));
    assert!(
        cvr_plan
            .notes
            .contains(&ClientImportNote::RemoteProfileNeedsRefresh {
                name: "BadCacheRemote".into(),
            })
    );
    assert!(
        cvr_plan
            .notes
            .contains(&ClientImportNote::ProfileAlreadyPresent {
                name: "DupRemote".into(),
            })
    );
    assert!(cvr_plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail }
            if detail.contains("LocalWithProvider") && detail.contains("proxy-providers.my_local")
    )));

    // 2. Clash Party disabled override skipped + JS helper warnings emitted for ClashParty
    let party_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(party_dir.path().join("override")).unwrap();
    std::fs::write(party_dir.path().join("mihomo.yaml"), "mixed-port: 7890\n").unwrap();
    std::fs::write(
        party_dir.path().join("override.yaml"),
        r#"items:
  - id: disabled_ov
    name: Disabled Override
    ext: yaml
    global: true
    disabled: true
  - id: party_js
    name: Party Helper JS
    ext: js
    global: true
"#,
    )
    .unwrap();
    std::fs::write(
        party_dir.path().join("override").join("disabled_ov.yaml"),
        "tcp-concurrent: true\n",
    )
    .unwrap();
    std::fs::write(
        party_dir.path().join("override").join("party_js.js"),
        "function main(c) { const x = b64d('YWJj'); return c; }\n",
    )
    .unwrap();
    let party_plan = read_client_import_plan(
        ImportClient::ClashParty,
        party_dir.path(),
        &current,
        &|_| true,
        &|_| None,
    )
    .expect("plan Clash Party");
    assert!(
        party_plan.global_merge.is_none(),
        "disabled override must be skipped"
    );
    assert!(party_plan.notes.iter().any(|n| matches!(
        n,
        ClientImportNote::PartialMapping { detail }
            if detail.contains("Clash Party JS override") && detail.contains("b64d")
    )));

    // 3. FlClash zip with single top-level directory AND WAL sidecar extracted alongside sqlite
    let wal_dir = tempfile::tempdir().unwrap();
    let db_path = wal_dir.path().join("database.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        conn.execute(
            "CREATE TABLE profiles (id INTEGER PRIMARY KEY, type TEXT, label TEXT, url TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO profiles (id, type, label, url) VALUES (1, 'url', 'WalProfile', 'https://fl.example.com/sub')",
            [],
        )
        .unwrap();
        // Keep WAL uncheckpointed by snapshotting files before closing connection.
        let zip_path = wal_dir.path().join("flclash-backup.zip");
        let zip_file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(zip_file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("flclash-export/config.json", opts).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.start_file("flclash-export/database.sqlite", opts)
            .unwrap();
        zip.write_all(&std::fs::read(&db_path).unwrap()).unwrap();
        let wal_path = wal_dir.path().join("database.sqlite-wal");
        if wal_path.exists() {
            zip.start_file("flclash-export/database.sqlite-wal", opts)
                .unwrap();
            zip.write_all(&std::fs::read(&wal_path).unwrap()).unwrap();
        }
        let shm_path = wal_dir.path().join("database.sqlite-shm");
        if shm_path.exists() {
            zip.start_file("flclash-export/database.sqlite-shm", opts)
                .unwrap();
            zip.write_all(&std::fs::read(&shm_path).unwrap()).unwrap();
        }
        zip.start_file("flclash-export/profiles/1.yaml", opts)
            .unwrap();
        zip.write_all(b"proxies:\n  - { name: fl1, type: direct }\nrules:\n  - MATCH,DIRECT\n")
            .unwrap();
        zip.finish().unwrap();

        let fl_plan = read_client_import_plan(
            ImportClient::FlClash,
            &zip_path,
            &current,
            &|_| true,
            &|_| None,
        )
        .expect("FlClash zip with top-level dir and WAL sidecar must import");
        assert_eq!(fl_plan.profiles.len(), 1);
        assert_eq!(fl_plan.profiles[0].name, "WalProfile");
    }
}

#[tokio::test]
async fn toggling_accept_invalid_certs_clears_route_memory_and_persists() {
    struct RouteRecordingFetcher {
        fail_direct: std::sync::atomic::AtomicBool,
        calls: Mutex<Vec<(Option<String>, bool)>>,
    }

    impl SubscriptionFetcher for RouteRecordingFetcher {
        fn fetch<'a>(
            &'a self,
            url: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>
        {
            Box::pin(async move {
                let default_opts = FetchOptions::default();
                self.fetch_with_options(url, &default_opts).await
            })
        }

        fn fetch_with_options<'a>(
            &'a self,
            _url: &'a str,
            options: &'a FetchOptions,
        ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>
        {
            let proxy = options.system_proxy.clone();
            let accept_invalid = options.accept_invalid_certs;
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push((proxy.clone(), accept_invalid));
                if proxy.is_none() && self.fail_direct.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(CoreError::Subscription(
                        "simulated direct TLS failure".into(),
                    ));
                }
                Ok(FetchedSubscription {
                    raw_yaml:
                        "proxies:\n  - { name: ok, type: direct }\nrules:\n  - MATCH,DIRECT\n"
                            .into(),
                    suggested_name: Some("CertSub".into()),
                    usage: None,
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let fetcher = Arc::new(RouteRecordingFetcher {
        fail_direct: std::sync::atomic::AtomicBool::new(true),
        calls: Mutex::new(Vec::new()),
    });
    // Provide an external OS system proxy so fallback from Direct -> SystemProxy succeeds and is
    // remembered in `fetch_route_memory`.
    let sysproxy = Arc::new(InMemorySystemProxyBackend::new(
        verve_sys::SystemProxySnapshot {
            enable: true,
            host: "127.0.0.1".into(),
            port: 18080,
            bypass: String::new(),
        },
    ));

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(Wave2MockKernel::new()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("a3-cert-route-mem"),
            system_proxy_backend: Some(sysproxy),
            subscription_fetcher: Some(Arc::clone(&fetcher) as Arc<dyn SubscriptionFetcher>),
            precheck_mixed_port: false,
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Initial import fails Direct and falls back to SystemProxy, caching SystemProxy in route memory.
    let sub_url = "https://selfsigned.example.com/sub.yaml";
    let entry = handle
        .bus()
        .import_remote_profile(sub_url, Some("CertSub".into()))
        .await
        .expect("import succeeds via system proxy fallback");
    {
        let calls = fetcher.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], (None, false));
        assert_eq!(calls[1], (Some("http://127.0.0.1:18080".into()), false));
    }

    // Subsequent refresh tries remembered SystemProxy route first (single call).
    fetcher.calls.lock().unwrap().clear();
    fetcher
        .fail_direct
        .store(false, std::sync::atomic::Ordering::SeqCst);
    handle
        .bus()
        .refresh_profile(&entry.id)
        .await
        .expect("cached route refresh succeeds");
    {
        let calls = fetcher.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], (Some("http://127.0.0.1:18080".into()), false));
    }

    // Enabling `accept_invalid_certs` on the same URL persists and clears `fetch_route_memory`.
    handle
        .bus()
        .update_profile_meta(&entry.id, "CertSub", None, None, false, None, None, true)
        .await
        .expect("update accept_invalid_certs");

    // Next refresh must NOT reuse the remembered SystemProxy route: it starts with Direct and
    // forwards `accept_invalid_certs: true`.
    fetcher.calls.lock().unwrap().clear();
    handle
        .bus()
        .refresh_profile(&entry.id)
        .await
        .expect("refresh after cert toggle succeeds on preferred direct route");
    {
        let calls = fetcher.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], (None, true));
    }

    // Toggling back to false also clears route memory and persists false on disk.
    handle
        .bus()
        .update_profile_meta(&entry.id, "CertSub", None, None, false, None, None, false)
        .await
        .expect("disable accept_invalid_certs");
    let reloaded = ConfigManager::open(dir.path())
        .unwrap()
        .load_syncable()
        .unwrap();
    assert!(matches!(
        reloaded
            .profiles
            .iter()
            .find(|p| p.id == entry.id)
            .unwrap()
            .source,
        verve_config::ProfileSource::Remote {
            accept_invalid_certs: false,
            ..
        }
    ));

    handle.shutdown().await.unwrap();
}
