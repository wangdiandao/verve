use super::*;
use verve_core::{
    TargetProbeOutcome as Outcome,
    service_probe::{Evidence, Service},
};

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn service_probe_preserves_host_order_and_isolates_failures_from_cache() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = Arc::new(ReliabilityMockKernel::new());
    kernel.state.delays.lock().unwrap().extend([
        ("https://api.github.com/".into(), Err("timeout".into())),
        (
            "https://docs.github.com/".into(),
            Err("private detail".into()),
        ),
    ]);
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "service-order",
        kernel,
        &InMemorySystemProxyBackend::default(),
    )
    .await;
    let bus = handle.bus();
    let node = Some("hk-01".to_owned());
    let offline = bus
        .probe_service(Service::GitHub, node.clone(), LIMIT)
        .await
        .unwrap();
    assert_eq!(
        offline.results,
        vec![Evidence::Node(Outcome::Unavailable); 3]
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
    for service in Service::ALL {
        let report = bus
            .probe_service(service, node.clone(), LIMIT)
            .await
            .unwrap();
        assert_eq!(report.node, node);
        assert!(report.tested_at_unix_secs > 0);
        assert_eq!(report.results.len(), service.hosts().len());
        assert!(!format!("{report:?}").contains("private detail"));
        let ok = Evidence::Node(Outcome::Measured { delay_ms: 42 });
        if service == Service::GitHub {
            assert_eq!(
                report.results,
                [
                    ok,
                    Evidence::Node(Outcome::Timeout),
                    Evidence::Node(Outcome::Failed)
                ]
            );
        } else {
            assert_eq!(report.results, vec![ok; 2]);
        }
    }
    assert_eq!(handle.snapshot().proxies.revision, revision);
    assert_eq!(db.get_delay_cache_entries().unwrap(), before);
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn service_probe_holds_one_batch_slot_and_discards_all_stale_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (gate, gate_rx) = watch::channel(false);
    let (started, _) = watch::channel(false);
    let kernel = Arc::new(ReliabilityMockKernel::with_delay_gate(started, gate_rx));
    let mut handle = spawn_truthfulness_coordinator(
        dir.path(),
        "service-cancel",
        kernel,
        &InMemorySystemProxyBackend::default(),
    )
    .await;
    let bus = handle.bus();
    bus.start_kernel().await.unwrap();
    bus.refresh_proxies().await.unwrap();
    let batch = || {
        let bus = bus.clone();
        tokio::spawn(async move {
            bus.probe_service(Service::GitHub, Some("hk-01".into()), LIMIT)
                .await
        })
    };
    let pending = batch();
    // The mock retains one base receiver and one receiver per live endpoint.
    assert!(wait_until(|| gate.receiver_count() == 4).await);
    let busy = bus
        .probe_service(Service::Netflix, Some("hk-01".into()), LIMIT)
        .await
        .unwrap();
    assert_eq!(busy.results, vec![Evidence::Busy; 2]);
    assert_eq!(
        bus.diagnose_target("http://127.0.0.1:1/", LIMIT)
            .await
            .unwrap(),
        verve_core::SystemProbeReport::Busy
    );
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert!(wait_until(|| gate.receiver_count() == 1).await);
    let timed = bus
        .probe_service(
            Service::YouTube,
            Some("hk-01".into()),
            Duration::from_millis(15),
        )
        .await
        .unwrap();
    assert_eq!(timed.results, vec![Evidence::Node(Outcome::Timeout); 2]);

    let pending = batch();
    assert!(wait_until(|| gate.receiver_count() == 4).await);
    handle
        .snapshots()
        .publish_runtime(|rt| rt.kernel_pid = Some(999999));
    gate.send(true).unwrap();
    assert_eq!(
        pending.await.unwrap().unwrap().results,
        vec![Evidence::Stale; 3]
    );
    handle.shutdown().await.unwrap();
}
