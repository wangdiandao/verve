//! Headless tests for streaming latency tests: per-node progress while a batch runs, group
//! test URLs, one probe per node in test-all runs, and discarding batches when the kernel stops.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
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
                probes: Mutex::new(Vec::new()),
                gated: Mutex::new(HashSet::new()),
                release: Semaphore::new(0),
            }),
        }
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
        self.state
            .probes
            .lock()
            .unwrap()
            .push((name.to_owned(), url.to_owned()));
        let gated = self.state.gated.lock().unwrap().contains(name);
        if gated {
            self.state
                .release
                .acquire()
                .await
                .expect("release semaphore open")
                .forget();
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

    // Visible groups in order: Proxy (hk, jp: default URL), then Auto (sg: its own URL; hk was
    // already probed). The hidden group's node is skipped.
    let all = handle
        .bus()
        .test_all_groups_delay(DEFAULT_URL, Duration::from_secs(5))
        .await
        .expect("test-all succeeds");
    assert_eq!(all.len(), 3);
    let mut probes = kernel.take_probes();
    probes.sort();
    assert_eq!(
        probes,
        vec![
            ("hk".to_owned(), DEFAULT_URL.to_owned()),
            ("jp".to_owned(), DEFAULT_URL.to_owned()),
            ("sg".to_owned(), AUTO_URL.to_owned()),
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

    kernel.release(1);
    let results = group_test.await.expect("join").expect("reply still sent");
    assert_eq!(results.get("jp"), Some(&None));
    let snap = handle.snapshot();
    assert!(
        snap.proxies.nodes.is_empty(),
        "a discarded batch must not republish the topology"
    );

    handle.bus().refresh_proxies().await.expect("refresh");
    assert_eq!(delay_of(&handle.snapshot(), "jp"), Some(72));

    handle.shutdown().await.unwrap();
}
