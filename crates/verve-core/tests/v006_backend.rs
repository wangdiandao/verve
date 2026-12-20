//! Headless integration & performance tests for 0.0.6 backend features in `verve-core`.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use verve_compiler::{CompilerPipeline, NoopScriptEngine};
use verve_config::{ConfigManager, ExternalControllerConfig, HotkeysConfig, REDACTED_PLACEHOLDER};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, ExitIpInfo, ExitIpLookup, ExitIpRoute,
    SnapshotStore, TelemetryHub,
};
use verve_kernel::{
    ConfigDiagnostic, ConnectionInfo, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, LogEntry, LogLevel, ProviderKind,
    ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyMode, ProxyNode, ProxyTopology,
    RemoteKernelStatus, RuleEntry, RuleSnapshot, ServiceIpcClient, TelemetryEvent, TelemetryKind,
    TelemetryStream,
};
use verve_sys::{
    GlobalHotkeyManager, HotkeyAction, HotkeyRegistrationFailureKind, HotkeySpec,
    InMemorySystemProxyBackend, OsEvent, OsEventBus,
};

#[derive(Default)]
struct KernelLog {
    current_secret: Option<String>,
    secret_history: Vec<Option<String>>,
    /// Sequence of `(op_name, secret_at_call_time)` to verify exact secret-rotation ordering.
    call_trace: Vec<(String, Option<String>)>,
    unfixed_groups: Vec<String>,
    selected_proxies: Vec<(String, String)>,
    topology: ProxyTopology,
    rules: RuleSnapshot,
    conn_streams: Vec<mpsc::UnboundedReceiver<Result<TelemetryEvent, KernelError>>>,
    log_streams: Vec<mpsc::UnboundedReceiver<Result<TelemetryEvent, KernelError>>>,
}

struct Mock006Kernel {
    state: Mutex<KernelLog>,
    open_telemetry_calls: AtomicUsize,
}

impl Mock006Kernel {
    fn new() -> Self {
        let mut nodes = BTreeMap::new();
        for name in ["hk-01", "jp-01", "DIRECT"] {
            nodes.insert(
                name.into(),
                ProxyNode {
                    name: name.into(),
                    protocol: if name == "DIRECT" {
                        "Direct".into()
                    } else {
                        "vless".into()
                    },
                    udp: true,
                    latest_delay_ms: Some(30),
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
                    now: Some("hk-01".into()),
                    fixed: None,
                    all: vec![
                        "Auto".into(),
                        "hk-01".into(),
                        "jp-01".into(),
                        "DIRECT".into(),
                    ],
                    hidden: false,
                    test_url: None,
                },
                ProxyGroup {
                    name: "Auto".into(),
                    kind: ProxyGroupKind::UrlTest,
                    now: Some("jp-01".into()),
                    fixed: Some("jp-01".into()),
                    all: vec!["hk-01".into(), "jp-01".into()],
                    hidden: false,
                    test_url: None,
                },
            ],
            nodes,
        };
        Self {
            state: Mutex::new(KernelLog {
                topology,
                ..Default::default()
            }),
            open_telemetry_calls: AtomicUsize::new(0),
        }
    }

    fn push_conn_stream(&self) -> mpsc::UnboundedSender<Result<TelemetryEvent, KernelError>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.state.lock().unwrap().conn_streams.push(rx);
        tx
    }

    fn push_log_stream(&self) -> mpsc::UnboundedSender<Result<TelemetryEvent, KernelError>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.state.lock().unwrap().log_streams.push(rx);
        tx
    }
}

impl ProxyKernel for Mock006Kernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_tun: true,
            supports_traffic_stream: true,
            supports_memory_stream: true,
            supports_connections_stream: true,
            supports_logs_stream: true,
            supports_delay_test: true,
            supports_providers: true,
        }
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(Some("v1.19.33-mock".into()))
    }

    async fn validate_config(&self, _path: &std::path::Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &std::path::Path) -> Result<(), KernelError> {
        let mut guard = self.state.lock().unwrap();
        let secret = guard.current_secret.clone();
        guard.call_trace.push(("reload_config".into(), secret));
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let mut guard = self.state.lock().unwrap();
        let secret = guard.current_secret.clone();
        guard.call_trace.push(("fetch_proxies".into(), secret));
        Ok(guard.topology.clone())
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        let mut guard = self.state.lock().unwrap();
        guard
            .selected_proxies
            .push((group.to_owned(), name.to_owned()));
        if let Some(g) = guard.topology.groups.iter_mut().find(|g| g.name == group) {
            g.now = Some(name.to_owned());
            if g.kind != ProxyGroupKind::Select {
                g.fixed = Some(name.to_owned());
            }
        }
        Ok(())
    }

    async fn unfix_proxy(&self, group: &str) -> Result<(), KernelError> {
        let mut guard = self.state.lock().unwrap();
        guard.unfixed_groups.push(group.to_owned());
        if let Some(g) = guard.topology.groups.iter_mut().find(|g| g.name == group) {
            g.fixed = None;
            g.now = g.all.first().cloned();
        }
        Ok(())
    }

    fn set_secret(&self, secret: Option<String>) {
        let mut guard = self.state.lock().unwrap();
        guard.current_secret = secret.clone();
        guard.secret_history.push(secret.clone());
        guard.call_trace.push(("set_secret".into(), secret));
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
        Ok(self.state.lock().unwrap().rules.clone())
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
        Ok(())
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        self.open_telemetry_calls.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.state.lock().unwrap();
        match kind {
            TelemetryKind::Connections if !guard.conn_streams.is_empty() => {
                let rx = guard.conn_streams.remove(0);
                return Ok(Box::pin(futures_util::stream::unfold(rx, |mut rx| async {
                    rx.recv().await.map(|item| (item, rx))
                })));
            }
            TelemetryKind::Logs if !guard.log_streams.is_empty() => {
                let rx = guard.log_streams.remove(0);
                return Ok(Box::pin(futures_util::stream::unfold(rx, |mut rx| async {
                    rx.recv().await.map(|item| (item, rx))
                })));
            }
            _ => {}
        }
        Err(KernelError::ControlEndpoint("no mock stream queued".into()))
    }
}

struct RecordingExitIpLookup {
    recorded_ports: Mutex<Vec<Option<u16>>>,
    delay: Duration,
}

impl RecordingExitIpLookup {
    fn new(delay: Duration) -> Self {
        Self {
            recorded_ports: Mutex::new(Vec::new()),
            delay,
        }
    }
}

impl ExitIpLookup for RecordingExitIpLookup {
    fn lookup<'a>(
        &'a self,
        proxy_port: Option<u16>,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>> {
        self.recorded_ports.lock().unwrap().push(proxy_port);
        let delay = self.delay;
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(ExitIpInfo {
                ip: if proxy_port.is_some() {
                    "203.0.113.99".into()
                } else {
                    "198.51.100.11".into()
                },
                country: Some("Japan".into()),
                region: Some("Tokyo".into()),
                city: Some("Tokyo".into()),
                isp: Some("MockISP".into()),
                asn: Some("AS64512".into()),
                via_proxy: proxy_port.is_some(),
                route: if proxy_port.is_some() {
                    ExitIpRoute::Proxy
                } else {
                    ExitIpRoute::Direct
                },
                checked_at_unix_secs: 1_760_000_000,
            })
        })
    }
}

#[derive(Default)]
struct MockServiceIpc {
    running_pid: Mutex<Option<u32>>,
    next_pid: AtomicUsize,
}

impl MockServiceIpc {
    fn new() -> Self {
        Self {
            running_pid: Mutex::new(None),
            next_pid: AtomicUsize::new(10_000),
        }
    }
}

impl ServiceIpcClient for MockServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _core_type: &'a str,
        _binary_path: &'a std::path::Path,
        _work_dir: &'a std::path::Path,
        _config_path: &'a std::path::Path,
        _control_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
            *self.running_pid.lock().unwrap() = Some(pid);
            Ok(pid)
        })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async move {
            *self.running_pid.lock().unwrap() = None;
            Ok(())
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let pid = *self.running_pid.lock().unwrap();
            Ok(RemoteKernelStatus {
                running: pid.is_some(),
                pid,
                ctrl_endpoint: Some(r"\\.\pipe\verve-mock-006".into()),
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

fn enable_mock_service_mode(
    config_manager: &ConfigManager,
    dir: &std::path::Path,
) -> (std::path::PathBuf, Arc<MockServiceIpc>, KernelSupervisor) {
    let fake_bin = dir.join("fake-mihomo.exe");
    std::fs::write(&fake_bin, b"stub").expect("write fake binary");
    let mut local = config_manager.load_local().expect("load local");
    local.service_mode_enabled = true;
    local.mihomo_binary_path = Some(fake_bin.clone());
    config_manager.save_local(&local).expect("save local");

    let ipc = Arc::new(MockServiceIpc::new());
    let supervisor = KernelSupervisor::Service(DaemonIpcSupervisor::new(
        Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
        "mihomo",
        r"\\.\pipe\verve-mock-006",
    ));
    (fake_bin, ipc, supervisor)
}

fn sample_connection(id: &str, host: &str, up: u64, down: u64) -> ConnectionInfo {
    ConnectionInfo {
        id: id.into(),
        host: host.into(),
        destination_ip: Some("1.1.1.1".into()),
        destination_port: Some(443),
        source_ip: "127.0.0.1".into(),
        source_port: "50000".into(),
        process: "verve.exe".into(),
        process_path: r"C:\verve.exe".into(),
        sniff_host: host.into(),
        network: "tcp".into(),
        conn_type: "HTTP".into(),
        rule: "MATCH".into(),
        rule_payload: String::new(),
        chains: vec!["Proxy".into(), "hk-01".into()],
        upload_bytes: up,
        download_bytes: down,
        upload_bps: 100,
        download_bps: 200,
        start_unix_ms: 1_700_000_000_000,
    }
}

#[tokio::test]
async fn exit_ip_lookup_routes_by_kernel_and_mode_and_does_not_block_command_loop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config");
    let (fake_bin, ipc, supervisor) = enable_mock_service_mode(&config_manager, dir.path());
    let kernel = Arc::new(Mock006Kernel::new());
    let exit_ip = Arc::new(RecordingExitIpLookup::new(Duration::from_millis(2_000)));

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(NoopScriptEngine)),
        supervisor,
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(ipc),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            exit_ip_lookup: Some(exit_ip.clone()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Kernel stopped -> direct probe (`proxy_port == None`, `via_proxy == false`).
    let direct_info = handle
        .bus()
        .lookup_exit_ip()
        .await
        .expect("direct exit ip lookup succeeds");
    assert!(!direct_info.via_proxy);
    assert_eq!(direct_info.route, ExitIpRoute::Direct);
    assert_eq!(direct_info.ip, "198.51.100.11");
    let rt_after_direct = handle.snapshot().runtime.clone();
    assert_eq!(
        rt_after_direct
            .exit_ip
            .as_ref()
            .map(|s| (&s.info.ip, s.stale)),
        Some((&"198.51.100.11".to_owned(), false))
    );

    // 2. Non-blocking check: issue a slow LookupExitIp and immediately run SetConfirmOnExit
    //    on the same CommandBus; SetConfirmOnExit must complete while the 2s lookup is still
    //    in flight (asserted on ordering rather than wall-clock time so slow CI disks don't flake).
    let bus_for_lookup = handle.bus().clone();
    let slow_task = tokio::spawn(async move { bus_for_lookup.lookup_exit_ip().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let fast_start = Instant::now();
    handle
        .bus()
        .set_confirm_on_exit(true)
        .await
        .expect("set_confirm_on_exit must not wait for slow exit ip lookup");
    assert!(
        !slow_task.is_finished(),
        "command loop was blocked by LookupExitIp: SetConfirmOnExit took {:?}",
        fast_start.elapsed()
    );
    assert!(handle.snapshot().settings.syncable.confirm_on_exit);
    let _ = slow_task.await.expect("join lookup").expect("lookup ok");

    // 3. Start kernel in Rule mode with System Proxy & TUN both off -> `ExitIpRoute::PortOnly`.
    handle
        .bus()
        .import_local_profile(
            "p1",
            "Main",
            "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .expect("import profile");
    handle
        .bus()
        .activate_profile("p1")
        .await
        .expect("activate profile");
    // Profile activation marks prior exit IP state stale.
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| s.stale)
    );
    handle.bus().start_kernel().await.expect("start kernel");

    let port_only_info = handle
        .bus()
        .lookup_exit_ip()
        .await
        .expect("port-only exit ip lookup succeeds");
    assert!(port_only_info.via_proxy);
    assert_eq!(port_only_info.route, ExitIpRoute::PortOnly);
    assert_eq!(port_only_info.ip, "203.0.113.99");
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| !s.stale && s.info.route == ExitIpRoute::PortOnly)
    );

    // 3b. Enable System Proxy -> marks stale, and next lookup reports `ExitIpRoute::Proxy`.
    handle
        .bus()
        .set_system_proxy(true)
        .await
        .expect("enable sysproxy");
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| s.stale)
    );
    let proxied_info = handle
        .bus()
        .lookup_exit_ip()
        .await
        .expect("proxied exit ip lookup succeeds");
    assert!(proxied_info.via_proxy);
    assert_eq!(proxied_info.route, ExitIpRoute::Proxy);
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| !s.stale && s.info.route == ExitIpRoute::Proxy)
    );

    // 3c. Selecting a proxy node marks exit IP stale.
    handle
        .bus()
        .select_proxy("Proxy", "hk-01")
        .await
        .expect("select proxy");
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| s.stale)
    );

    // 4. Switch to Direct mode while running -> marks stale and lookup goes direct (`ExitIpRoute::Direct`).
    handle
        .bus()
        .set_proxy_mode(ProxyMode::Direct)
        .await
        .expect("set direct mode");
    let direct_while_running = handle
        .bus()
        .lookup_exit_ip()
        .await
        .expect("direct-mode exit ip lookup succeeds");
    assert!(!direct_while_running.via_proxy);
    assert_eq!(direct_while_running.route, ExitIpRoute::Direct);

    // 5. Stopping kernel marks exit IP stale.
    handle.bus().stop_kernel().await.expect("stop kernel");
    assert!(
        handle
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|s| s.stale)
    );

    let ports = exit_ip.recorded_ports.lock().unwrap().clone();
    assert_eq!(ports, vec![None, None, Some(7897), Some(7897), None]);

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn external_controller_compile_reload_and_secret_rotation_ordering() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config");
    let (fake_bin, ipc, supervisor) = enable_mock_service_mode(&config_manager, dir.path());
    let kernel = Arc::new(Mock006Kernel::new());

    let mut handle = AppCoordinator::spawn(
        config_manager.clone(),
        CompilerPipeline::new(Arc::new(NoopScriptEngine)),
        supervisor,
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(ipc),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Import profile with raw external-controller / secret / CORS that must be stripped by default.
    let raw_sub = r#"
external-controller: 0.0.0.0:9090
secret: raw-subscription-leak
external-controller-cors:
  allow-origins:
    - "*"
rules:
  - MATCH,DIRECT
"#;
    handle
        .bus()
        .import_local_profile("p1", "Main", raw_sub, None)
        .await
        .expect("import");
    let committed = handle.bus().activate_profile("p1").await.expect("activate");
    assert!(!committed.yaml.contains("raw-subscription-leak"));
    assert!(!committed.yaml.contains("external-controller:"));
    assert!(!committed.yaml.contains("external-controller-cors:"));

    handle.bus().start_kernel().await.expect("start kernel");

    // Weak secret must be rejected without mutating settings.
    let weak_err = handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9091".into(),
            secret: "12345678".into(),
            cors_allow_origins: vec![],
            cors_allow_private_network: false,
        })
        .await
        .expect_err("weak secret must be rejected");
    assert!(weak_err.to_string().contains("external_controller.secret"));
    assert!(
        !handle
            .snapshot()
            .settings
            .syncable
            .external_controller
            .enabled
    );

    // Enable external controller with strong secret #1 while kernel is running.
    // Mihomo binds external-controller/secret at process startup, so this performs a full restart
    // and updates the Bearer secret BEFORE probing the restarted kernel!
    let pid_before = handle.snapshot().runtime.kernel_pid;
    kernel.state.lock().unwrap().call_trace.clear();
    handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9091".into(),
            secret: "SecretOne#2026".into(),
            cors_allow_origins: vec!["https://metacubex.github.io".into()],
            cors_allow_private_network: true,
        })
        .await
        .expect("enable external controller");

    assert_ne!(handle.snapshot().runtime.kernel_pid, pid_before);
    {
        let trace = kernel.state.lock().unwrap().call_trace.clone();
        assert_eq!(
            trace[0],
            ("set_secret".into(), Some("SecretOne#2026".into()))
        );
        assert_eq!(
            trace[1],
            ("fetch_proxies".into(), Some("SecretOne#2026".into()))
        );
    }
    let active_yaml = std::fs::read_to_string(config_manager.runtime_dir().join("active.yaml"))
        .expect("read active.yaml");
    assert!(active_yaml.contains("127.0.0.1:9091"));
    assert!(active_yaml.contains("SecretOne#2026"));
    assert!(active_yaml.contains("external-controller-cors:"));

    // Rotate secret from SecretOne#2026 -> SecretTwo#2026 while running (full restart).
    let pid_mid = handle.snapshot().runtime.kernel_pid;
    kernel.state.lock().unwrap().call_trace.clear();
    handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9092".into(),
            secret: "SecretTwo#2026".into(),
            cors_allow_origins: vec![],
            cors_allow_private_network: false,
        })
        .await
        .expect("rotate external controller secret");

    assert_ne!(handle.snapshot().runtime.kernel_pid, pid_mid);
    {
        let trace = kernel.state.lock().unwrap().call_trace.clone();
        assert_eq!(
            trace[0],
            ("set_secret".into(), Some("SecretTwo#2026".into()))
        );
        assert_eq!(
            trace[1],
            ("fetch_proxies".into(), Some("SecretTwo#2026".into()))
        );
    }

    // Disable external controller: full restart with set_secret(None), YAML stripped.
    let pid_after = handle.snapshot().runtime.kernel_pid;
    kernel.state.lock().unwrap().call_trace.clear();
    handle
        .bus()
        .update_external_controller_settings(ExternalControllerConfig {
            enabled: false,
            listen_addr: "127.0.0.1:9092".into(),
            secret: "SecretTwo#2026".into(),
            cors_allow_origins: vec![],
            cors_allow_private_network: false,
        })
        .await
        .expect("disable external controller");

    assert_ne!(handle.snapshot().runtime.kernel_pid, pid_after);
    {
        let trace = kernel.state.lock().unwrap().call_trace.clone();
        assert_eq!(trace[0], ("set_secret".into(), None));
        assert_eq!(trace[1], ("fetch_proxies".into(), None));
    }
    let stripped_yaml = std::fs::read_to_string(config_manager.runtime_dir().join("active.yaml"))
        .expect("read stripped active.yaml");
    assert!(!stripped_yaml.contains("SecretTwo#2026"));
    assert!(!stripped_yaml.contains("external-controller:"));
    assert!(!stripped_yaml.contains("external-controller-cors:"));

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn hotkeys_sync_conflict_reporting_and_os_event_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config");
    let (fake_bin, ipc, supervisor) = enable_mock_service_mode(&config_manager, dir.path());
    let kernel = Arc::new(Mock006Kernel::new());
    let os_events = OsEventBus::default();

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(NoopScriptEngine)),
        supervisor,
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(ipc),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            os_events: Some(os_events.clone()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Pre-occupy a shortcut on a rival manager to trigger a real OS conflict on Windows.
    let rival_bus = OsEventBus::default();
    let rival = GlobalHotkeyManager::new(rival_bus).expect("spawn rival hotkey manager");
    let conflict_spec = HotkeySpec::parse("Ctrl+Alt+Shift+F11").expect("parse conflict spec");
    let rival_registered = rival
        .register(HotkeyAction::ToggleTun, conflict_spec)
        .is_ok();

    let report = handle
        .bus()
        .update_hotkeys(HotkeysConfig {
            enabled: true,
            toggle_window: Some("ctrl+alt+shift+f10".into()),
            toggle_system_proxy: None,
            toggle_tun: Some("Ctrl+Alt+Shift+F11".into()),
            cycle_proxy_mode: None,
            restart_kernel: None,
        })
        .await
        .expect("update_hotkeys succeeds with conflict report");

    // Verify canonicalized config persisted and published.
    let saved = &handle.snapshot().settings.syncable.hotkeys;
    assert!(saved.enabled);
    assert_eq!(saved.toggle_window.as_deref(), Some("Ctrl+Alt+Shift+F10"));
    assert_eq!(saved.toggle_tun.as_deref(), Some("Ctrl+Alt+Shift+F11"));

    if cfg!(windows) && rival_registered {
        let err = report
            .error_for(HotkeyAction::ToggleTun)
            .expect("rival shortcut must produce conflict error");
        assert_eq!(err.kind, HotkeyRegistrationFailureKind::AlreadyRegistered);
        assert!(report.registered.contains_key(&HotkeyAction::ToggleWindow));
    }

    // Only the Windows rival guard owns an OS registration; elsewhere it is a plain value.
    #[cfg_attr(not(windows), allow(clippy::drop_non_drop))]
    drop(rival);

    // Import, activate, and start the kernel first so System Proxy & TUN hotkeys operate on a
    // running supervised kernel.
    handle
        .bus()
        .import_local_profile(
            "p1",
            "Main",
            "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .expect("import");
    handle.bus().activate_profile("p1").await.expect("activate");
    let pid1 = handle.bus().start_kernel().await.expect("start kernel");

    // Emit OsEvent::HotkeyTriggered events and verify coordinator state transitions!
    assert!(!handle.snapshot().runtime.system_proxy_enabled);
    os_events.emit(OsEvent::HotkeyTriggered(HotkeyAction::ToggleSystemProxy));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !handle.snapshot().runtime.system_proxy_enabled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ToggleSystemProxy hotkey should enable system proxy");

    // CycleProxyMode: Rule -> Global -> Direct -> Rule.
    assert_eq!(handle.snapshot().runtime.proxy_mode, ProxyMode::Rule);
    for expected in [ProxyMode::Global, ProxyMode::Direct, ProxyMode::Rule] {
        os_events.emit(OsEvent::HotkeyTriggered(HotkeyAction::CycleProxyMode));
        tokio::time::timeout(Duration::from_secs(2), async {
            while handle.snapshot().runtime.proxy_mode != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("CycleProxyMode hotkey should transition to {expected:?}"));
    }

    // ToggleTun hotkey flips tun_enabled.
    assert!(!handle.snapshot().runtime.tun_enabled);
    os_events.emit(OsEvent::HotkeyTriggered(HotkeyAction::ToggleTun));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !handle.snapshot().runtime.tun_enabled {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ToggleTun hotkey should enable TUN");

    // ToggleWindow is ignored by core (handled by verve-app) without error.
    os_events.emit(OsEvent::HotkeyTriggered(HotkeyAction::ToggleWindow));

    // RestartKernel hotkey restarts a running kernel with a fresh PID.
    os_events.emit(OsEvent::HotkeyTriggered(HotkeyAction::RestartKernel));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rt = &handle.snapshot().runtime;
            if rt.kernel_running && rt.kernel_pid.is_some() && rt.kernel_pid != Some(pid1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("RestartKernel hotkey should restart kernel with a new PID");

    // Disable hotkeys unregisters everything cleanly.
    let disabled_report = handle
        .bus()
        .update_hotkeys(HotkeysConfig {
            enabled: false,
            ..Default::default()
        })
        .await
        .expect("disable hotkeys");
    assert!(disabled_report.registered.is_empty());

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn closed_connections_ring_buffer_lease_drop_and_clear_and_p2_commands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config");
    let (fake_bin, ipc, supervisor) = enable_mock_service_mode(&config_manager, dir.path());
    let kernel = Arc::new(Mock006Kernel::new());
    let conn_tx = kernel.push_conn_stream();

    let mut handle = AppCoordinator::spawn(
        config_manager.clone(),
        CompilerPipeline::new(Arc::new(NoopScriptEngine)),
        supervisor,
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(fake_bin),
            service_ipc_client: Some(ipc),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Closed connections ring buffer (cap 200) + lease drop clearing active connections.
    let lease = handle.telemetry().acquire(TelemetryKind::Connections);

    // Frame 1: 225 active connections.
    let mut batch1 = Vec::with_capacity(225);
    for i in 0..225 {
        let mut c = sample_connection(&format!("conn-{i:03}"), "example.com", 100, 200);
        c.start_unix_ms = 1_700_000_000_000 + i as u64;
        batch1.push(c);
    }
    conn_tx
        .send(Ok(TelemetryEvent::Connections {
            upload_total: 22_500,
            download_total: 45_000,
            connections: batch1,
        }))
        .expect("send frame 1");

    tokio::time::timeout(Duration::from_secs(2), async {
        while handle.snapshot().activity.connections.len() != 225 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("frame 1 populated");

    // Frame 2: only 1 new connection remains -> all 225 previous connections closed -> capped to 200!
    conn_tx
        .send(Ok(TelemetryEvent::Connections {
            upload_total: 22_600,
            download_total: 45_200,
            connections: vec![sample_connection("conn-live", "live.example.com", 10, 20)],
        }))
        .expect("send frame 2");

    tokio::time::timeout(Duration::from_secs(2), async {
        while handle.snapshot().activity.closed_connections.len() != 200 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("closed connections capped at 200");

    {
        let act = &handle.snapshot().activity;
        assert_eq!(act.connections.len(), 1);
        assert_eq!(act.closed_connections.len(), 200);
        // Oldest 25 evicted, newest 200 (conn-025..=conn-224) retained, rates zeroed.
        assert_eq!(act.closed_connections.front().unwrap().info.id, "conn-025");
        assert_eq!(act.closed_connections.back().unwrap().info.id, "conn-224");
        assert_eq!(act.closed_connections.back().unwrap().info.upload_bps, 0);
        assert_eq!(act.closed_connections.back().unwrap().info.download_bps, 0);
        assert!(act.closed_connections.back().unwrap().closed_unix_ms > 0);
    }

    // Dropping the last Connections lease immediately clears active connections while keeping closed history!
    drop(lease);
    assert!(handle.snapshot().activity.connections.is_empty());
    assert_eq!(handle.snapshot().activity.closed_connections.len(), 200);

    // 2. TrimIdleMemory clears connections & rules while preserving closed_connections!
    handle.snapshots().publish_activity(|a| {
        a.connections = Arc::new(vec![sample_connection("tmp", "tmp.test", 1, 2)]);
        a.rules = Arc::new(vec![RuleEntry {
            kind: "MATCH".into(),
            payload: String::new(),
            proxy: "DIRECT".into(),
        }]);
    });
    assert_eq!(handle.snapshot().activity.rules.len(), 1);
    let _trimmed = handle
        .bus()
        .trim_idle_memory()
        .await
        .expect("trim idle memory");
    assert!(handle.snapshot().activity.connections.is_empty());
    assert!(handle.snapshot().activity.rules.is_empty());
    assert_eq!(handle.snapshot().activity.closed_connections.len(), 200);

    // 3. ClearClosedConnections empties closed_connections and bumps closed_connections_rev.
    let prev_closed_rev = handle.snapshot().activity.closed_connections_rev;
    handle
        .bus()
        .clear_closed_connections()
        .await
        .expect("clear closed connections");
    assert!(handle.snapshot().activity.closed_connections.is_empty());
    assert!(handle.snapshot().activity.closed_connections_rev > prev_closed_rev);

    // 4. ReorderProfiles + UnfixProxy + SetConfirmOnExit.
    for (id, name) in [("p-a", "Alpha"), ("p-b", "Beta"), ("p-c", "Gamma")] {
        handle
            .bus()
            .import_local_profile(
                id,
                name,
                "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
                None,
            )
            .await
            .expect("import profile");
    }
    handle
        .bus()
        .reorder_profiles(vec!["p-c".into(), "p-a".into(), "p-b".into()])
        .await
        .expect("reorder profiles");
    let profile_ids: Vec<String> = handle
        .snapshot()
        .profiles
        .profiles
        .iter()
        .map(|p| p.id.clone())
        .collect();
    assert_eq!(profile_ids, vec!["p-c", "p-a", "p-b"]);
    let settings_ids: Vec<String> = handle
        .snapshot()
        .settings
        .syncable
        .profiles
        .iter()
        .map(|p| p.id.clone())
        .collect();
    assert_eq!(settings_ids, vec!["p-c", "p-a", "p-b"]);

    // Invalid permutation rejected without mutating order.
    assert!(
        handle
            .bus()
            .reorder_profiles(vec!["p-c".into(), "p-c".into(), "p-b".into()])
            .await
            .is_err()
    );

    // UnfixProxy clears kernel pin AND removes persisted SQLite selection.
    handle
        .bus()
        .activate_profile("p-a")
        .await
        .expect("activate");
    handle
        .bus()
        .select_proxy("Auto", "jp-01")
        .await
        .expect("pin auto group");
    assert_eq!(
        handle
            .snapshot()
            .proxies
            .groups
            .iter()
            .find(|g| g.name == "Auto")
            .and_then(|g| g.fixed.as_deref()),
        Some("jp-01")
    );
    handle.bus().unfix_proxy("Auto").await.expect("unfix Auto");
    assert_eq!(
        kernel.state.lock().unwrap().unfixed_groups,
        vec!["Auto".to_string()]
    );
    assert_eq!(
        handle
            .snapshot()
            .proxies
            .groups
            .iter()
            .find(|g| g.name == "Auto")
            .and_then(|g| g.fixed.as_deref()),
        None
    );
    let persisted = config_manager
        .open_state_store()
        .expect("open state store")
        .get_proxy_selections("p-a")
        .expect("get selections");
    assert!(!persisted.contains_key("Auto"));

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn diagnostics_preview_zip_bundle_redacts_all_secrets_and_exports_logs_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_manager = ConfigManager::open(dir.path()).expect("open config");
    let kernel = Arc::new(Mock006Kernel::new());

    // Seed sensitive syncable & local configuration BEFORE spawning coordinator.
    let mut syncable = config_manager.load_syncable().expect("load syncable");
    syncable.external_controller = ExternalControllerConfig {
        enabled: true,
        listen_addr: "127.0.0.1:9090".into(),
        secret: "TopSecretCtrl#9999".into(),
        cors_allow_origins: vec!["https://metacubex.github.io".into()],
        cors_allow_private_network: true,
    };
    syncable.profiles.push(verve_config::ProfileEntry {
        id: "remote-1".into(),
        name: "Secret Airport".into(),
        source: verve_config::ProfileSource::Remote {
            url: "https://sub.secret-airport.net/link?token=SubSecretToken555".into(),
            update_interval_mins: None,
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        },
        file_name: "remote-1.yaml".into(),
        merge_file_name: None,
        script_file_name: None,
    });
    syncable.active_profile_id = Some("remote-1".into());
    config_manager
        .save_syncable(&syncable)
        .expect("save syncable");

    let mut local = config_manager.load_local().expect("load local");
    local.webdav = verve_config::WebDavConfig {
        enabled: true,
        url: "https://alice:WebDavPass88@dav.example.com/verve?apikey=davtoken".into(),
        username: "alice".into(),
        password: "WebDavPass88".into(),
        remote_dir: "verve-backups".into(),
        backup_passphrase: "VaultMasterPassphrase77".into(),
        auto_sync_interval_mins: Some(60),
        use_proxy: false,
    };
    config_manager.save_local(&local).expect("save local");

    // Write active.yaml with proxy credentials, provider URLs, and external controller secret.
    let active_yaml = r#"
mixed-port: 7897
external-controller: 127.0.0.1:9090
secret: TopSecretCtrl#9999
proxies:
  - name: hk-01
    type: vless
    server: hk.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    password: NodePassword444
proxy-providers:
  sub:
    type: http
    url: https://provider.secret/nodes?key=ProvKey333
rules:
  - MATCH,DIRECT
"#;
    std::fs::write(
        config_manager.runtime_dir().join("active.yaml"),
        active_yaml,
    )
    .expect("write active.yaml");

    // Write a rotated application log file containing leaked secrets/tokens.
    std::fs::write(
        config_manager.logs_dir().join("verve.log.2026-12-01"),
        concat!(
            "2026-12-01T10:00:00Z INFO auth header Bearer TopSecretCtrl#9999\n",
            "2026-12-01T10:00:01Z WARN fetching https://sub.secret-airport.net/link?token=SubSecretToken555\n",
            "2026-12-01T10:00:02Z ERROR webdav failed password=LogPassword222\n",
        ),
    )
    .expect("write rotated log");

    let mut handle = AppCoordinator::spawn(
        config_manager,
        CompilerPipeline::new(Arc::new(NoopScriptEngine)),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Seed in-memory kernel logs too.
    handle.snapshots().publish_activity(|a| {
        let logs = Arc::make_mut(&mut a.logs);
        logs.push_back(LogEntry {
            level: LogLevel::Info,
            payload: "connected via Bearer TopSecretCtrl#9999".into(),
            timestamp_unix_ms: 3_723_456, // 01:02:03.456 UTC
        });
        logs.push_back(LogEntry {
            level: LogLevel::Error,
            payload: "upstream failed for VaultMasterPassphrase77".into(),
            timestamp_unix_ms: 3_724_000,
        });
    });

    // 1. BuildDiagnosticPreview.
    let preview = handle
        .bus()
        .build_diagnostic_preview()
        .await
        .expect("build diagnostic preview");
    assert!(preview.summary_text.contains("Verve "));
    let sys_json: serde_json::Value =
        serde_json::from_str(&preview.system_info_json).expect("valid system-info.json");
    assert_eq!(sys_json["os"], std::env::consts::OS);
    assert_eq!(sys_json["counts"]["profiles"], 1);
    assert!(
        preview
            .redacted_settings_toml
            .contains(REDACTED_PLACEHOLDER)
    );
    assert!(preview.redacted_local_toml.contains(REDACTED_PLACEHOLDER));
    assert!(preview.redacted_active_yaml.contains(REDACTED_PLACEHOLDER));
    assert!(preview.recent_logs_tail.contains(REDACTED_PLACEHOLDER));

    // 2. ExportDiagnosticBundle -> open ZIP and verify ZERO secret leakage across ALL files!
    let zip_path = dir.path().join("verve-diagnostics.zip");
    handle
        .bus()
        .export_diagnostic_bundle(&zip_path)
        .await
        .expect("export diagnostic bundle");

    let file = std::fs::File::open(&zip_path).expect("open zip");
    let mut archive = zip::ZipArchive::new(file).expect("read zip archive");
    let mut names: Vec<String> = Vec::new();
    let mut combined_contents = String::new();
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).expect("zip entry");
        names.push(entry.name().expect("zip entry name").into_owned());
        let mut buf = String::new();
        entry.read_to_string(&mut buf).expect("read utf8 zip entry");
        combined_contents.push_str(&buf);
        combined_contents.push('\n');
    }
    names.sort();
    assert_eq!(
        names,
        vec![
            "active.redacted.yaml",
            "local.redacted.toml",
            "recent-logs.txt",
            "settings.redacted.toml",
            "system-info.json",
        ]
    );

    for forbidden in [
        "TopSecretCtrl#9999",
        "SubSecretToken555",
        "WebDavPass88",
        "davtoken",
        "VaultMasterPassphrase77",
        "NodePassword444",
        "11111111-2222-3333-4444-555555555555",
        "ProvKey333",
        "LogPassword222",
    ] {
        assert!(
            !combined_contents.contains(forbidden),
            "diagnostic ZIP leaked secret `{forbidden}`!"
        );
    }

    // 3. ExportLogsText -> verify atomic file write and [HH:MM:SS.mmm] [LEVEL] payload formatting.
    let logs_txt_path = dir.path().join("exported-logs.txt");
    let exported_count = handle
        .bus()
        .export_logs_text(&logs_txt_path)
        .await
        .expect("export logs text");
    assert_eq!(exported_count, 2);
    let logs_txt = std::fs::read_to_string(&logs_txt_path).expect("read exported logs");
    assert!(logs_txt.contains("[01:02:03.456] [INFO] connected via Bearer <REDACTED>\n"));
    assert!(logs_txt.contains("[01:02:04.000] [ERROR] upstream failed for <REDACTED>\n"));
    assert!(!logs_txt.contains("TopSecretCtrl#9999"));
    assert!(!logs_txt.contains("VaultMasterPassphrase77"));

    // 3b. Filtered WYSIWYG ExportLogsText -> only >= Error lines matching query are written & sanitized.
    let filtered_txt_path = dir.path().join("exported-logs-filtered.txt");
    let filtered_count = handle
        .bus()
        .export_logs_text_filtered(
            &filtered_txt_path,
            Some(LogLevel::Error),
            Some("upstream".into()),
        )
        .await
        .expect("export filtered logs text");
    assert_eq!(filtered_count, 1);
    let filtered_txt = std::fs::read_to_string(&filtered_txt_path).expect("read filtered logs");
    assert!(!filtered_txt.contains("[INFO]"));
    assert!(filtered_txt.contains("[01:02:04.000] [ERROR] upstream failed for <REDACTED>\n"));
    assert!(!filtered_txt.contains("VaultMasterPassphrase77"));

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn stress_10k_rules_and_10k_connections_zero_clone_and_log_batching() {
    let snapshots = Arc::new(SnapshotStore::default());
    let kernel = Arc::new(Mock006Kernel::new());
    let conn_tx = kernel.push_conn_stream();
    let log_tx = kernel.push_log_stream();
    let hub = TelemetryHub::new(Arc::clone(&kernel), Arc::clone(&snapshots));

    // 1. Seed 12,000 rules into ActivitySlice and capture exact Arc pointer + rules_rev.
    let big_rules: Vec<RuleEntry> = (0..12_000)
        .map(|i| RuleEntry {
            kind: "DOMAIN-SUFFIX".into(),
            payload: format!("service-{i}.example.com"),
            proxy: "Proxy".into(),
        })
        .collect();
    snapshots.publish_activity(|a| {
        a.rules = Arc::new(big_rules);
    });
    let rules_arc_before = Arc::clone(&snapshots.snapshot().activity.rules);
    let rules_rev_before = snapshots.snapshot().activity.rules_rev;
    assert_eq!(rules_arc_before.len(), 12_000);
    assert_eq!(rules_rev_before, 1);

    // 2. Stream 10,000 active connections -> then 9,500 (500 closed) and verify speed + zero rule clone!
    let _conn_lease = hub.acquire(TelemetryKind::Connections);
    let start = Instant::now();
    let frame1: Vec<ConnectionInfo> = (0..10_000)
        .map(|i| {
            let mut c = sample_connection(
                &format!("c-{i:05}"),
                "cdn.example.com",
                i as u64,
                i as u64 * 2,
            );
            c.start_unix_ms = 1_700_000_000_000 + i as u64;
            c
        })
        .collect();
    conn_tx
        .send(Ok(TelemetryEvent::Connections {
            upload_total: 1_000_000,
            download_total: 2_000_000,
            connections: frame1,
        }))
        .expect("send 10k frame 1");

    tokio::time::timeout(Duration::from_secs(5), async {
        while snapshots.snapshot().activity.connections.len() != 10_000 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("10k connections published quickly");

    // Frame 2 drops the first 500 connections so 500 close at once -> capped cleanly at 200.
    let frame2: Vec<ConnectionInfo> = (500..10_000)
        .map(|i| {
            let mut c = sample_connection(
                &format!("c-{i:05}"),
                "cdn.example.com",
                (i as u64) + 100,
                (i as u64 * 2) + 200,
            );
            c.start_unix_ms = 1_700_000_000_000 + i as u64;
            c
        })
        .collect();
    conn_tx
        .send(Ok(TelemetryEvent::Connections {
            upload_total: 1_500_000,
            download_total: 3_000_000,
            connections: frame2,
        }))
        .expect("send 9.5k frame 2");

    tokio::time::timeout(Duration::from_secs(5), async {
        while snapshots.snapshot().activity.closed_connections.len() != 200 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("500 closed connections diffed & capped to 200 quickly");

    let conn_elapsed = start.elapsed();
    assert!(
        conn_elapsed < Duration::from_secs(3),
        "10k connections update + diff took too long: {conn_elapsed:?}"
    );

    // 3. Burst 500 log lines and verify batching drastically reduces ActivitySlice publications
    //    while NEVER cloning the 12,000 rules Arc!
    let _log_lease = hub.acquire(TelemetryKind::Logs);
    let rev_before_logs = snapshots.snapshot().activity.revision;
    let logs_rev_before = snapshots.snapshot().activity.logs_rev;
    for i in 0..500 {
        log_tx
            .send(Ok(TelemetryEvent::Log(LogEntry {
                level: LogLevel::Info,
                payload: format!("burst log line {i}"),
                timestamp_unix_ms: 1_700_000_000_000 + i as u64,
            })))
            .expect("send burst log");
    }

    tokio::time::timeout(Duration::from_secs(3), async {
        while snapshots.snapshot().activity.logs.len() != 500 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("500 batched log lines flushed");

    let snap_after = snapshots.snapshot();
    // Critical zero-clone invariant: rules Arc pointer and rules_rev MUST be identical!
    assert!(Arc::ptr_eq(&rules_arc_before, &snap_after.activity.rules));
    assert_eq!(snap_after.activity.rules_rev, rules_rev_before);

    // Batching invariant: 500 logs must publish in far fewer than 500 revisions (<= 20 batches).
    let log_revs_delta = snap_after.activity.logs_rev - logs_rev_before;
    assert!(
        log_revs_delta <= 20,
        "expected batched log publishing (<=20 revs for 500 logs), got {log_revs_delta} (total rev delta {})",
        snap_after.activity.revision - rev_before_logs
    );

    hub.shutdown().await;
}

#[tokio::test]
async fn update_all_rule_providers_caps_concurrency_at_4_and_summarizes_partial_failures() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use verve_core::RuleProviderUpdateState;
    use verve_core::kernel::{ControlEndpoint, ProxyTopology, RuleProviderInfo, RuleSnapshot};

    struct ConcurrencyProviderKernel {
        providers: Vec<RuleProviderInfo>,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        updated_calls: Mutex<Vec<String>>,
    }

    impl ProxyKernel for ConcurrencyProviderKernel {
        fn capabilities(&self) -> KernelCapabilities {
            KernelCapabilities {
                supports_tun: true,
                supports_traffic_stream: true,
                supports_memory_stream: true,
                supports_connections_stream: true,
                supports_logs_stream: true,
                supports_delay_test: true,
                supports_providers: true,
            }
        }
        async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
            Ok(Some("mihomo-test".into()))
        }
        async fn validate_config(
            &self,
            _path: &std::path::Path,
        ) -> Result<(), Vec<ConfigDiagnostic>> {
            Ok(())
        }
        async fn reload_config(&self, _path: &std::path::Path) -> Result<(), KernelError> {
            Ok(())
        }
        async fn set_mode(&self, _mode: ProxyMode) -> Result<(), KernelError> {
            Ok(())
        }
        async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
            Ok(ProxyTopology::default())
        }
        async fn select_proxy(&self, _group: &str, _node: &str) -> Result<(), KernelError> {
            Ok(())
        }
        async fn test_delay(
            &self,
            _node: &str,
            _url: &str,
            _timeout: Duration,
        ) -> Result<u16, KernelError> {
            Ok(25)
        }
        async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
            Ok(RuleSnapshot {
                rules: Vec::new(),
                providers: self.providers.clone(),
            })
        }
        async fn fetch_proxy_providers(
            &self,
        ) -> Result<Vec<verve_core::kernel::ProxyProviderInfo>, KernelError> {
            Ok(Vec::new())
        }
        async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
            assert_eq!(kind, ProviderKind::Rule);
            let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            self.updated_calls.lock().unwrap().push(name.to_owned());
            if name.starts_with("fail-") {
                return Err(KernelError::Protocol(format!(
                    "HTTP 502 upstream failure for {name}"
                )));
            }
            Ok(())
        }
        async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
            Ok(())
        }
        async fn open_telemetry(
            &self,
            _kind: TelemetryKind,
        ) -> Result<TelemetryStream, KernelError> {
            Ok(Box::pin(futures_util::stream::pending()))
        }
    }

    let providers: Vec<RuleProviderInfo> = [
        "ok-1", "fail-a", "ok-2", "ok-3", "fail-b", "ok-4", "ok-5", "ok-6",
    ]
    .into_iter()
    .map(|name| RuleProviderInfo {
        name: name.into(),
        behavior: "domain".into(),
        vehicle_type: "HTTP".into(),
        rule_count: 100,
        updated_at: Some("2026-04-15T12:00:00Z".into()),
    })
    .collect();

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = ConfigManager::open(dir.path()).expect("open config");
    let kernel = Arc::new(ConcurrencyProviderKernel {
        providers,
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
        updated_calls: Mutex::new(Vec::new()),
    });
    let mut handle = AppCoordinator::spawn(
        cfg,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b14-provider-batch"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let report = handle
        .bus()
        .update_all_providers(ProviderKind::Rule)
        .await
        .expect("batch provider update must return structured report");
    assert_eq!(report.updated, 6);
    assert_eq!(report.failed.len(), 2);
    assert_eq!(report.failed[0].0, "fail-a");
    assert_eq!(report.failed[1].0, "fail-b");
    assert!(report.failed[0].1.contains("fail-a"));
    assert!(report.failed[1].1.contains("fail-b"));

    let peak = kernel.max_in_flight.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&peak),
        "expected bounded concurrency in 2..=4 for 8 providers, observed peak={peak}"
    );
    assert_eq!(kernel.updated_calls.lock().unwrap().len(), 8);

    let activity = handle.snapshots().snapshot().activity.clone();
    assert!(
        activity.rule_provider_batch.is_none(),
        "batch progress must clear after completion"
    );
    assert_eq!(activity.rule_provider_updates.len(), 2);
    assert!(matches!(
        activity.rule_provider_updates.get("fail-a"),
        Some(RuleProviderUpdateState::Failed { .. })
    ));
    assert!(matches!(
        activity.rule_provider_updates.get("fail-b"),
        Some(RuleProviderUpdateState::Failed { .. })
    ));
    assert!(!activity.rule_provider_updates.contains_key("ok-1"));

    handle.shutdown().await.expect("shutdown");
}
