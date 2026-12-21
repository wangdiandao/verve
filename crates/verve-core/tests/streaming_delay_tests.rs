//! Headless tests for streaming latency tests: per-node progress while a batch runs, group
//! test URLs, one probe per node in test-all runs, and discarding batches when the kernel stops.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Semaphore;
use verve_compiler::CompilerPipeline;
use verve_config::ConfigManager;
use verve_core::{AppCoordinator, AppSnapshot, CoordinatorConfig, SnapshotStore};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyNode,
    ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_sys::InMemorySystemProxyBackend;

const DEFAULT_URL: &str = "http://www.gstatic.com/generate_204";
const AUTO_URL: &str = "https://cp.cloudflare.com/generate_204";

struct MockState {
    topology: ProxyTopology,
    delays: Mutex<BTreeMap<String, Result<u16, String>>>,
    scripted: Mutex<BTreeMap<String, VecDeque<Result<u16, KernelError>>>>,
    probe_sleep: Mutex<Option<Duration>>,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    probes: Mutex<Vec<(String, String)>>,
    gated: Mutex<HashSet<String>>,
    release: Semaphore,
}

#[derive(Clone)]
struct MockKernel {
    state: Arc<MockState>,
}

fn group(name: &str, kind: ProxyGroupKind, all: &[&str], test_url: Option<&str>) -> ProxyGroup {
    ProxyGroup {
        name: name.into(),
        kind,
        now: all.first().map(|n| (*n).to_owned()),
        fixed: None,
        all: all.iter().map(|n| (*n).to_owned()).collect(),
        hidden: false,
        test_url: test_url.map(str::to_owned),
    }
}

impl MockKernel {
    fn new() -> Self {
        let mut hidden = group("Hidden", ProxyGroupKind::Select, &["us"], None);
        hidden.hidden = true;
        let groups = vec![
            group(
                "Proxy",
                ProxyGroupKind::Select,
                &["hk", "jp", "Auto", "DIRECT"],
                None,
            ),
            group(
                "Auto",
                ProxyGroupKind::UrlTest,
                &["hk", "sg"],
                Some(AUTO_URL),
            ),
            hidden,
        ];
        let nodes = ["hk", "jp", "sg", "us"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    ProxyNode {
                        name: name.to_owned(),
                        protocol: "trojan".into(),
                        udp: true,
                        latest_delay_ms: None,
                        delay_state: Default::default(),
                        delay_tested_at_unix_secs: None,
                        dialer_proxy: None,
                        alive: true,
                    },
                )
            })
            .collect();
        let delays = [("hk", 35), ("jp", 72), ("sg", 48), ("us", 120)]
            .into_iter()
            .map(|(name, ms)| (name.to_owned(), Ok(ms)))
            .collect();
        Self {
            state: Arc::new(MockState {
                topology: ProxyTopology { groups, nodes },
                delays: Mutex::new(delays),
                scripted: Mutex::new(BTreeMap::new()),
                probe_sleep: Mutex::new(None),
                in_flight: AtomicUsize::new(0),
                peak_in_flight: AtomicUsize::new(0),
                probes: Mutex::new(Vec::new()),
                gated: Mutex::new(HashSet::new()),
                release: Semaphore::new(0),
            }),
        }
    }

    fn with_many_nodes(count: usize, probe_sleep: Duration) -> Self {
        let names: Vec<String> = (0..count).map(|i| format!("node-{i:02}")).collect();
        let groups = vec![ProxyGroup {
            name: "Large".into(),
            kind: ProxyGroupKind::Select,
            now: names.first().cloned(),
            fixed: None,
            all: names.clone(),
            hidden: false,
            test_url: None,
        }];
        let nodes = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    ProxyNode {
                        name: name.clone(),
                        protocol: "vless".into(),
                        udp: true,
                        latest_delay_ms: None,
                        delay_state: Default::default(),
                        delay_tested_at_unix_secs: None,
                        dialer_proxy: None,
                        alive: true,
                    },
                )
            })
            .collect();
        let delays = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), Ok(20 + u16::try_from(i).unwrap_or(0))))
            .collect();
        Self {
            state: Arc::new(MockState {
                topology: ProxyTopology { groups, nodes },
                delays: Mutex::new(delays),
                scripted: Mutex::new(BTreeMap::new()),
                probe_sleep: Mutex::new(Some(probe_sleep)),
                in_flight: AtomicUsize::new(0),
                peak_in_flight: AtomicUsize::new(0),
                probes: Mutex::new(Vec::new()),
                gated: Mutex::new(HashSet::new()),
                release: Semaphore::new(0),
            }),
        }
    }

    fn script_outcomes(&self, node: &str, outcomes: Vec<Result<u16, KernelError>>) {
        self.state
            .scripted
            .lock()
            .unwrap()
            .insert(node.to_owned(), outcomes.into());
    }

    fn peak_in_flight(&self) -> usize {
        self.state.peak_in_flight.load(Ordering::SeqCst)
    }

    /// Holds probes of `node` until [`Self::release`] is called.
    fn gate(&self, node: &str) {
        self.state.gated.lock().unwrap().insert(node.to_owned());
    }

    fn release(&self, count: usize) {
        self.state.release.add_permits(count);
    }

    fn set_delay(&self, node: &str, delay: Result<u16, String>) {
        self.state
            .delays
            .lock()
            .unwrap()
            .insert(node.to_owned(), delay);
    }

    fn take_probes(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.state.probes.lock().unwrap())
    }
}

impl ProxyKernel for MockKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(self.state.topology.clone())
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
        let active = self.state.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.state
            .peak_in_flight
            .fetch_max(active, Ordering::SeqCst);
        struct InFlightGuard<'a>(&'a AtomicUsize);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _guard = InFlightGuard(&self.state.in_flight);

        self.state
            .probes
            .lock()
            .unwrap()
            .push((name.to_owned(), url.to_owned()));
        let probe_sleep = *self.state.probe_sleep.lock().unwrap();
        if let Some(sleep) = probe_sleep {
            tokio::time::sleep(sleep).await;
        }
        let gated = self.state.gated.lock().unwrap().contains(name);
        if gated {
            self.state
                .release
                .acquire()
                .await
                .expect("release semaphore open")
                .forget();
        }
        if let Some(next) = self
            .state
            .scripted
            .lock()
            .unwrap()
            .get_mut(name)
            .and_then(VecDeque::pop_front)
        {
            return next;
        }
        match self.state.delays.lock().unwrap().get(name) {
            Some(Ok(ms)) => Ok(*ms),
            Some(Err(msg)) => Err(KernelError::Protocol(msg.clone())),
            None => Err(KernelError::Protocol(format!("unexpected probe `{name}`"))),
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

fn spawn(
    dir: &Path,
    kernel: &MockKernel,
    session: &str,
) -> verve_core::CoordinatorHandle<MockKernel> {
    AppCoordinator::spawn(
        ConfigManager::open(dir).expect("config manager"),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(kernel.clone()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session(session),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator")
}

async fn wait_for(snapshots: &SnapshotStore, what: &str, predicate: impl Fn(&AppSnapshot) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !predicate(&snapshots.snapshot()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn delay_of(snapshot: &AppSnapshot, node: &str) -> Option<u16> {
    snapshot
        .proxies
        .nodes
        .get(node)
        .and_then(|n| n.latest_delay_ms)
}

fn testing(nodes: &[&str]) -> BTreeSet<String> {
    nodes.iter().map(|n| (*n).to_owned()).collect()
}

#[tokio::test]
async fn group_results_appear_while_slower_probes_are_still_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::new();
    let mut handle = spawn(dir.path(), &kernel, "delay-stream-progress");
    let snapshots = Arc::clone(handle.snapshots());
    handle.bus().refresh_proxies().await.expect("refresh");

    kernel.gate("jp");
    let bus = handle.bus().clone();
    let group_test = tokio::spawn(async move {
        bus.test_group_delay("Proxy", DEFAULT_URL, Duration::from_secs(5))
            .await
    });

    wait_for(
        &snapshots,
        "hk's result while jp is still probing",
        |snap| delay_of(snap, "hk") == Some(35) && snap.proxies.delay_testing == testing(&["jp"]),
    )
    .await;
    assert_eq!(delay_of(&snapshots.snapshot(), "jp"), None);

    kernel.release(1);
    let results = group_test
        .await
        .expect("join")
        .expect("group test succeeds");
    assert_eq!(results.get("hk"), Some(&Some(35)));
    assert_eq!(results.get("jp"), Some(&Some(72)));
    let snap = handle.snapshot();
    assert_eq!(delay_of(&snap, "jp"), Some(72));
    assert!(snap.proxies.delay_testing.is_empty());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn groups_use_their_own_test_url_and_test_all_probes_each_node_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::new();
    let mut handle = spawn(dir.path(), &kernel, "delay-stream-urls");

    let auto = handle
        .bus()
        .test_group_delay("Auto", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("group test succeeds");
    assert_eq!(auto.len(), 2);
    let mut probes = kernel.take_probes();
    probes.sort();
    assert_eq!(
        probes,
        vec![
            ("hk".to_owned(), AUTO_URL.to_owned()),
            ("sg".to_owned(), AUTO_URL.to_owned()),
        ]
    );

    // Groups in order: Proxy (hk, jp: default URL; nested Auto -> sg: AUTO_URL; hk was already
    // probed), then Hidden (us: default URL).
    let all = handle
        .bus()
        .test_all_groups_delay(DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("test-all succeeds");
    assert_eq!(all.len(), 4);
    let mut probes = kernel.take_probes();
    probes.sort();
    assert_eq!(
        probes,
        vec![
            ("hk".to_owned(), DEFAULT_URL.to_owned()),
            ("jp".to_owned(), DEFAULT_URL.to_owned()),
            ("sg".to_owned(), AUTO_URL.to_owned()),
            ("us".to_owned(), DEFAULT_URL.to_owned()),
        ]
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn single_node_test_reports_kernel_errors_and_clears_the_in_flight_marker() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::new();
    let mut handle = spawn(dir.path(), &kernel, "delay-stream-single");
    handle.bus().refresh_proxies().await.expect("refresh");

    let delay = handle
        .bus()
        .test_delay("sg", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("single test succeeds");
    assert_eq!(delay, 48);
    assert_eq!(delay_of(&handle.snapshot(), "sg"), Some(48));

    kernel.set_delay("sg", Err("timeout".into()));
    let err = handle
        .bus()
        .test_delay("sg", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect_err("failed probe is an error");
    assert!(err.to_string().contains("timeout"), "{err}");
    let snap = handle.snapshot();
    assert_eq!(delay_of(&snap, "sg"), None);
    assert!(snap.proxies.delay_testing.is_empty());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn stopping_the_kernel_discards_results_of_running_tests() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::new();
    let mut handle = spawn(dir.path(), &kernel, "delay-stream-discard");
    let snapshots = Arc::clone(handle.snapshots());
    handle.bus().refresh_proxies().await.expect("refresh");
    handle
        .bus()
        .test_delay("jp", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("cache jp's latency");

    // jp now fails, but only after the kernel was stopped: its failure must not wipe the cache.
    kernel.set_delay("jp", Err("kernel gone".into()));
    kernel.gate("jp");
    let bus = handle.bus().clone();
    let group_test = tokio::spawn(async move {
        bus.test_group_delay("Proxy", DEFAULT_URL, Duration::from_secs(5))
            .await
    });
    wait_for(&snapshots, "jp to be in flight", |snap| {
        snap.proxies.delay_testing.contains("jp")
    })
    .await;

    let _ = handle.bus().stop_kernel().await;
    let snap = handle.snapshot();
    assert!(snap.proxies.nodes.is_empty());
    assert!(snap.proxies.delay_testing.is_empty());

    // `discard_all()` cancels the generation token immediately on stop, so the in-flight probe
    // aborts right away without waiting for `kernel.release(1)` or republishing stale topology.
    let err = tokio::time::timeout(Duration::from_secs(2), group_test)
        .await
        .expect("cancelled delay test finishes promptly")
        .expect("join")
        .expect_err("cancelled delay test reports ChannelClosed");
    assert!(
        matches!(err, verve_core::CoreError::ChannelClosed),
        "expected ChannelClosed after kernel stop, got: {err:?}"
    );
    let snap = handle.snapshot();
    assert!(
        snap.proxies.nodes.is_empty(),
        "a discarded batch must not republish the topology"
    );

    handle.bus().refresh_proxies().await.expect("refresh");
    assert_eq!(delay_of(&handle.snapshot(), "jp"), Some(72));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn timeout_probe_retries_once_and_non_timeout_errors_do_not_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::new();
    kernel.script_outcomes("hk", vec![Err(KernelError::Timeout), Ok(41)]);
    kernel.script_outcomes(
        "jp",
        vec![
            Err(KernelError::Protocol(
                "mihomo API GET /proxies/jp/delay failed with 504 Gateway Timeout: timeout".into(),
            )),
            Ok(63),
        ],
    );
    kernel.script_outcomes(
        "sg",
        vec![
            Err(KernelError::Protocol(
                "mihomo API GET /proxies/sg/delay failed with 503 Service Unavailable: refused"
                    .into(),
            )),
            Ok(99),
        ],
    );
    let mut handle = spawn(dir.path(), &kernel, "delay-timeout-retry");
    handle.bus().refresh_proxies().await.expect("refresh");

    let hk = handle
        .bus()
        .test_delay("hk", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("timed-out probe recovers on retry");
    assert_eq!(hk, 41);

    let jp = handle
        .bus()
        .test_delay("jp", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("504 gateway timeout recovers on retry");
    assert_eq!(jp, 63);

    let sg_err = handle
        .bus()
        .test_delay("sg", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect_err("non-timeout 503 error must not retry");
    assert!(sg_err.to_string().contains("503"), "{sg_err}");

    let probes = kernel.take_probes();
    let count_of = |name: &str| probes.iter().filter(|(n, _)| n == name).count();
    assert_eq!(count_of("hk"), 2);
    assert_eq!(count_of("jp"), 2);
    assert_eq!(count_of("sg"), 1);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_delay_test_respects_concurrency_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = MockKernel::with_many_nodes(24, Duration::from_millis(80));
    let mut handle = spawn(dir.path(), &kernel, "delay-concurrency-cap");
    handle.bus().refresh_proxies().await.expect("refresh");

    let results = handle
        .bus()
        .test_group_delay("Large", DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("large batch succeeds");
    assert_eq!(results.len(), 24);
    assert!(results.values().all(Option::is_some));

    let peak = kernel.peak_in_flight();
    assert!(
        (2..=12).contains(&peak),
        "expected concurrent probes capped at 12, saw peak {peak}"
    );

    handle.shutdown().await.unwrap();
}

#[derive(Clone)]
struct GroupDelayAwareKernel {
    topology: Arc<Mutex<ProxyTopology>>,
    group_delay_calls: Arc<Mutex<Vec<(String, String)>>>,
    node_delay_calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl ProxyKernel for GroupDelayAwareKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(self.topology.lock().unwrap().clone())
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
        self.node_delay_calls
            .lock()
            .unwrap()
            .push((name.to_owned(), url.to_owned()));
        Ok(match name {
            "jp" => 70,
            _ => 90,
        })
    }

    async fn test_group_delay(
        &self,
        group: &str,
        url: &str,
        _timeout: Duration,
    ) -> Result<BTreeMap<String, u16>, KernelError> {
        self.group_delay_calls
            .lock()
            .unwrap()
            .push((group.to_owned(), url.to_owned()));
        let mut topo = self.topology.lock().unwrap();
        if let Some(auto) = topo.groups.iter_mut().find(|g| g.name == group) {
            // Simulate Mihomo immediately switching automatic group `now` to the fastest node.
            auto.now = Some("sg".into());
        }
        let mut map = BTreeMap::new();
        if group == "Auto" {
            map.insert("hk".into(), 60);
            map.insert("sg".into(), 25);
        } else if group == "SmartGroup" {
            map.insert("sg".into(), 22);
            map.insert("us".into(), 110);
        }
        Ok(map)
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

#[tokio::test]
async fn test_all_groups_invokes_group_delay_on_automatic_groups_and_reselects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let groups = vec![
        group("Proxy", ProxyGroupKind::Select, &["jp", "Auto"], None),
        group(
            "Auto",
            ProxyGroupKind::UrlTest,
            &["hk", "sg"],
            Some(AUTO_URL),
        ),
        group("SmartGroup", ProxyGroupKind::Smart, &["sg", "us"], None),
    ];
    let nodes = ["hk", "jp", "sg", "us"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                ProxyNode {
                    name: name.to_owned(),
                    protocol: "trojan".into(),
                    udp: true,
                    latest_delay_ms: None,
                    delay_state: Default::default(),
                    delay_tested_at_unix_secs: None,
                    dialer_proxy: None,
                    alive: true,
                },
            )
        })
        .collect();
    let kernel = GroupDelayAwareKernel {
        topology: Arc::new(Mutex::new(ProxyTopology { groups, nodes })),
        group_delay_calls: Arc::new(Mutex::new(Vec::new())),
        node_delay_calls: Arc::new(Mutex::new(Vec::new())),
    };
    let mut handle = AppCoordinator::spawn(
        ConfigManager::open(dir.path()).expect("config manager"),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(kernel.clone()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("delay-all-auto-reselect"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let results = handle
        .bus()
        .test_all_groups_delay(DEFAULT_URL, Duration::from_secs(10))
        .await
        .expect("test all succeeds");
    assert_eq!(results.len(), 4);
    assert_eq!(results.get("hk"), Some(&Some(60)));
    assert_eq!(results.get("jp"), Some(&Some(70)));
    assert_eq!(results.get("us"), Some(&Some(110)));
    assert!(matches!(results.get("sg"), Some(Some(22 | 25))));

    let mut group_calls = kernel.group_delay_calls.lock().unwrap().clone();
    group_calls.sort();
    assert_eq!(
        group_calls,
        vec![
            ("Auto".to_owned(), AUTO_URL.to_owned()),
            ("SmartGroup".to_owned(), DEFAULT_URL.to_owned()),
        ],
        "AllGroups must probe every automatic group via /group/{{group}}/delay"
    );

    let node_calls = kernel.node_delay_calls.lock().unwrap().clone();
    assert_eq!(
        node_calls,
        vec![("jp".to_owned(), DEFAULT_URL.to_owned())],
        "nodes already covered by automatic group delay calls must not be re-probed individually"
    );

    let snap = handle.snapshot();
    let auto_group = snap
        .proxies
        .groups
        .iter()
        .find(|g| g.name == "Auto")
        .expect("Auto group present");
    assert_eq!(
        auto_group.now.as_deref(),
        Some("sg"),
        "refreshed topology must reflect Mihomo's newly selected fastest node"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn delay_states_distinguish_timeout_error_v1_restart_and_backfill_dialer_proxy() {
    use verve_kernel::ProxyDelayState;

    struct FourStateKernel;

    impl ProxyKernel for FourStateKernel {
        fn capabilities(&self) -> KernelCapabilities {
            KernelCapabilities::default()
        }
        async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
            Ok(())
        }
        async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
            Ok(())
        }
        async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
            let mut nodes = BTreeMap::new();
            for name in ["ok-node", "timeout-node", "err-node"] {
                nodes.insert(
                    name.to_owned(),
                    ProxyNode {
                        name: name.to_owned(),
                        protocol: "vless".into(),
                        udp: true,
                        latest_delay_ms: None,
                        delay_state: ProxyDelayState::Untested,
                        delay_tested_at_unix_secs: None,
                        dialer_proxy: None,
                        alive: true,
                    },
                );
            }
            Ok(ProxyTopology {
                groups: vec![ProxyGroup {
                    name: "Proxy".into(),
                    kind: ProxyGroupKind::Select,
                    now: Some("ok-node".into()),
                    fixed: None,
                    all: vec!["ok-node".into(), "timeout-node".into(), "err-node".into()],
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
            name: &str,
            _url: &str,
            _timeout: Duration,
        ) -> Result<u16, KernelError> {
            match name {
                "ok-node" => Ok(37),
                "timeout-node" => Err(KernelError::Timeout),
                "err-node" => Err(KernelError::Protocol("connection refused".into())),
                other => Err(KernelError::Protocol(format!("unexpected {other}"))),
            }
        }
        async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
            Ok(RuleSnapshot::default())
        }
        async fn update_provider(&self, _k: ProviderKind, _n: &str) -> Result<(), KernelError> {
            Ok(())
        }
        async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
            Ok(())
        }
        async fn open_telemetry(&self, _k: TelemetryKind) -> Result<TelemetryStream, KernelError> {
            Err(KernelError::Unsupported("telemetry"))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    verve_config::atomic_write_str(
        &cfg_mgr.active_yaml_path(),
        "proxies:\n  - name: ok-node\n    type: vless\n    dialer-proxy: Entry-HK\nrules:\n  - MATCH,DIRECT\n",
    )
    .unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(FourStateKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b2-delay-four-state"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let topo = handle.bus().refresh_proxies().await.unwrap();
    assert_eq!(
        topo.nodes["ok-node"].dialer_proxy.as_deref(),
        Some("Entry-HK")
    );
    assert_eq!(topo.nodes["timeout-node"].dialer_proxy, None);

    let batch = handle
        .bus()
        .test_group_delay(
            "Proxy",
            "http://cp.cloudflare.com/generate_204",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(batch.get("ok-node"), Some(&Some(37)));
    assert_eq!(batch.get("timeout-node"), Some(&None));
    assert_eq!(batch.get("err-node"), Some(&None));

    let snap = handle.snapshot();
    assert_eq!(
        snap.proxies.nodes["ok-node"].delay_state,
        ProxyDelayState::Measured { delay_ms: 37 }
    );
    assert!(
        snap.proxies.nodes["ok-node"]
            .delay_tested_at_unix_secs
            .is_some()
    );
    assert_eq!(
        snap.proxies.nodes["ok-node"].dialer_proxy.as_deref(),
        Some("Entry-HK")
    );
    assert_eq!(
        snap.proxies.nodes["timeout-node"].delay_state,
        ProxyDelayState::Timeout
    );
    assert_eq!(
        snap.proxies.nodes["err-node"].delay_state,
        ProxyDelayState::Error
    );

    handle.bus().refresh_proxies().await.unwrap();
    let snap2 = handle.snapshot();
    assert_eq!(
        snap2.proxies.nodes["timeout-node"].delay_state,
        ProxyDelayState::Timeout
    );
    assert_eq!(
        snap2.proxies.nodes["err-node"].delay_state,
        ProxyDelayState::Error
    );

    handle.shutdown().await.unwrap();

    let cfg_mgr_reopen = ConfigManager::open(dir.path()).unwrap();
    let mut handle2 = AppCoordinator::spawn(
        cfg_mgr_reopen,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(FourStateKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b2-delay-four-state-reopen"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("respawn coordinator");

    let reopened = handle2.bus().refresh_proxies().await.unwrap();
    assert_eq!(
        reopened.nodes["ok-node"].delay_state,
        ProxyDelayState::Measured { delay_ms: 37 }
    );
    assert!(
        reopened.nodes["ok-node"]
            .delay_tested_at_unix_secs
            .is_some()
    );
    assert_eq!(
        reopened.nodes["timeout-node"].delay_state,
        ProxyDelayState::Untested
    );
    assert_eq!(
        reopened.nodes["err-node"].delay_state,
        ProxyDelayState::Untested
    );

    handle2.shutdown().await.unwrap();
}
