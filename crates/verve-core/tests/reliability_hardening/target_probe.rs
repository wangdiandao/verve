use super::*;
use verve_core::{ProbeTarget, TargetProbeOutcome as Outcome};

const URL: &str = "https://probe.example.org:8443/private?token=hidden";
const LIMIT: Duration = Duration::from_secs(5);

#[test]
fn only_explicit_http_targets_enter_the_queue() {
    for bad in [
        "file:///hidden",
        "https://name:hidden@host/",
        "https://@host",
        "https:///missing",
        "https://host:0",
        "https://host/hidden#fragment",
        "https://host/a\nb",
        "https:\\host",
        "host",
        &format!("https://host/{}", "a".repeat(2048)),
    ] {
        let err = ProbeTarget::parse(bad).unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)));
        assert!(!err.to_string().contains("hidden"));
    }
    assert!(ProbeTarget::parse("http://[::1]:8080/").is_ok());
    let target = ProbeTarget::parse(URL).unwrap();
    assert!(!format!("{target:?}").contains("hidden"));
}

#[tokio::test]
async fn one_off_probe_keeps_cache_and_proxy_snapshot_intact() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "probe-cache",
        Arc::clone(&kernel),
        &InMemorySystemProxyBackend::default(),
    )
    .await;
    let bus = handle.bus();
    assert_eq!(
        bus.probe_target("hk-01", URL, LIMIT).await.unwrap().outcome,
        Outcome::Unavailable
    );
    bus.start_kernel().await.unwrap();
    bus.refresh_proxies().await.unwrap();
    let db = ConfigManager::open(dir.path())
        .unwrap()
        .open_state_store()
        .unwrap();
    db.set_delay_ms("hk-01", 123, 1_700_000_000).unwrap();
    let before = db.get_delay_cache_entries().unwrap();
    let revision = handle.snapshot().proxies.revision;
    for name in ["DIRECT", "Proxy", "unknown"] {
        assert_eq!(
            bus.probe_target(name, URL, LIMIT).await.unwrap().outcome,
            Outcome::Unavailable
        );
    }
    let report = bus.probe_target("hk-01", URL, LIMIT).await.unwrap();
    assert_eq!(report.outcome, Outcome::Measured { delay_ms: 42 });
    assert_eq!(report.node, "hk-01");
    assert_eq!(report.origin, "https://probe.example.org:8443");
    assert!(report.tested_at_unix_secs > 0);
    assert_eq!(
        bus.probe_target("jp-timeout", URL, LIMIT)
            .await
            .unwrap()
            .outcome,
        Outcome::Timeout
    );
    kernel
        .state
        .delays
        .lock()
        .unwrap()
        .insert("hk-01".into(), Err(URL.into()));
    let failed = bus.probe_target("hk-01", URL, LIMIT).await.unwrap();
    assert_eq!(failed.outcome, Outcome::Failed);
    assert!(!format!("{failed:?}").contains("hidden"));
    assert_eq!(handle.snapshot().proxies.revision, revision);
    assert_eq!(db.get_delay_cache_entries().unwrap(), before);
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn blocked_target_probe_has_a_deadline_and_discards_stale_replies() {
    let dir = tempfile::tempdir().unwrap();
    let (gate, gate_rx) = watch::channel(false);
    let (started, mut started_rx) = watch::channel(false);
    let kernel = Arc::new(ReliabilityMockKernel::with_delay_gate(started, gate_rx));
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "probe-stale",
        kernel,
        &InMemorySystemProxyBackend::default(),
    )
    .await;
    let bus = handle.bus();
    bus.start_kernel().await.unwrap();
    bus.refresh_proxies().await.unwrap();
    let route = handle.snapshot().proxies.probe_route("hk-01").unwrap();
    let mut topology = handle.snapshot().proxies.as_ref().clone();
    topology
        .nodes
        .get_mut("jp-timeout")
        .unwrap()
        .latest_delay_ms = Some(3);
    assert_eq!(topology.probe_route("hk-01"), Some(route.clone()));
    topology.nodes.get_mut("hk-01").unwrap().dialer_proxy = Some("jp-timeout".into());
    assert_ne!(topology.probe_route("hk-01"), Some(route));
    topology.nodes.get_mut("jp-timeout").unwrap().dialer_proxy = Some("hk-01".into());
    assert_eq!(topology.probe_route("hk-01"), None);
    let first = bus.clone();
    let pending = tokio::spawn(async move { first.probe_target("hk-01", URL, LIMIT).await });
    tokio::time::timeout(LIMIT, started_rx.wait_for(|v| *v))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        bus.probe_target("jp-timeout", URL, LIMIT)
            .await
            .unwrap()
            .outcome,
        Outcome::Busy
    );
    handle
        .snapshots()
        .publish_runtime(|rt| rt.kernel_pid = Some(999999));
    gate.send(true).unwrap();
    assert_eq!(pending.await.unwrap().unwrap().outcome, Outcome::Stale);
    gate.send(false).unwrap();
    assert_eq!(
        bus.probe_target("hk-01", URL, Duration::from_millis(10))
            .await
            .unwrap()
            .outcome,
        Outcome::Timeout
    );
    gate.send(true).unwrap();
    assert_eq!(
        bus.probe_target("hk-01", URL, LIMIT).await.unwrap().outcome,
        Outcome::Measured { delay_ms: 35 }
    );
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn dropping_the_probe_future_releases_the_slot_and_stops_io() {
    let dir = tempfile::tempdir().unwrap();
    let (gate, gate_rx) = watch::channel(false);
    let (started, mut started_rx) = watch::channel(false);
    let kernel = Arc::new(ReliabilityMockKernel::with_delay_gate(started, gate_rx));
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "probe-cancel",
        kernel,
        &InMemorySystemProxyBackend::default(),
    )
    .await;
    handle.bus().start_kernel().await.unwrap();
    handle.bus().refresh_proxies().await.unwrap();
    let bus = handle.bus().clone();
    let pending = tokio::spawn(async move { bus.probe_target("hk-01", URL, LIMIT).await });
    tokio::time::timeout(LIMIT, started_rx.wait_for(|v| *v))
        .await
        .unwrap()
        .unwrap();
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert!(wait_until(|| gate.receiver_count() == 1).await);
    gate.send(true).unwrap();
    assert_eq!(
        handle
            .bus()
            .probe_target("hk-01", URL, LIMIT)
            .await
            .unwrap()
            .outcome,
        Outcome::Measured { delay_ms: 35 }
    );
    handle.shutdown().await.unwrap();
}
