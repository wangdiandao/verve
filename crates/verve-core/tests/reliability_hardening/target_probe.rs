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

mod system_route {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use verve_core::{ProbeStage::*, StageResult::*, SystemProbeReport::*};

    #[tokio::test]
    async fn stopped_kernel_reports_headers_without_following_redirect_or_retaining_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = spawn_truthfulness_coordinator(
            dir.path(),
            "system-route",
            Arc::new(ReliabilityMockKernel::new()),
            &InMemorySystemProxyBackend::default(),
        )
        .await;
        assert!(!handle.snapshot().runtime.kernel_running);
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let origin = format!("http://localhost:{}", addr.port());
        let url = format!("{origin}/private?token=hidden");
        let serve = async {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let text = String::from_utf8(request).unwrap();
            assert!(text.starts_with("HEAD /private?token=hidden HTTP/1.1\r\n"));
            let agents: Vec<_> = text
                .lines()
                .filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("user-agent")
                        .then(|| value.trim())
                })
                .collect();
            assert_eq!(agents, ["Verve"]);
            assert!(
                text.to_lowercase()
                    .contains(&format!("host: localhost:{}", addr.port()))
            );
            socket
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /hidden\r\nContent-Length: 1000\r\n\r\n",
                )
                .await
                .unwrap();
        };
        let bus = handle.bus();
        let (result, ()) = tokio::time::timeout(LIMIT + LIMIT, async {
            tokio::join!(bus.diagnose_target(&url, LIMIT), serve)
        })
        .await
        .unwrap();
        let report = result.unwrap();
        assert!(!format!("{report:?}").contains("hidden"));
        let Attempted {
            origin: actual,
            stages,
            status,
        } = report
        else {
            panic!()
        };
        assert_eq!(origin, actual);
        assert_eq!(status, Some(302));
        assert!(matches!(
            stages.as_slice(),
            [
                (Dns, Completed(_)),
                (Tcp, Completed(_)),
                (Http, Completed(_))
            ]
        ));
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn tls_failure_stops_before_http_and_ip_literal_skips_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = spawn_truthfulness_coordinator(
            dir.path(),
            "system-tls",
            Arc::new(ReliabilityMockKernel::new()),
            &InMemorySystemProxyBackend::default(),
        )
        .await;
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", server.local_addr().unwrap());
        let serve = async {
            let (mut socket, _) = server.accept().await.unwrap();
            assert_eq!(socket.read_u8().await.unwrap(), 0x16);
            socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n")
                .await
                .unwrap();
        };
        let bus = handle.bus();
        let (result, ()) = tokio::time::timeout(LIMIT + LIMIT, async {
            tokio::join!(bus.diagnose_target(&url, LIMIT), serve)
        })
        .await
        .unwrap();
        let Attempted {
            stages,
            status: None,
            ..
        } = result.unwrap()
        else {
            panic!()
        };
        assert!(matches!(
            stages.as_slice(),
            [(Tcp, Completed(_)), (Tls, Failed(_))]
        ));
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_system_probe_closes_socket_and_releases_shared_slot_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = spawn_truthfulness_coordinator(
            dir.path(),
            "system-cancel",
            Arc::new(ReliabilityMockKernel::new()),
            &InMemorySystemProxyBackend::default(),
        )
        .await;
        handle.bus().start_kernel().await.unwrap();
        handle.bus().refresh_proxies().await.unwrap();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        let bus = handle.bus().clone();
        let target = url.clone();
        let pending = tokio::spawn(async move { bus.diagnose_target(&target, LIMIT).await });
        let (mut socket, _) = tokio::time::timeout(LIMIT, server.accept())
            .await
            .unwrap()
            .unwrap();
        let bus = handle.bus();
        assert_eq!(
            bus.probe_target("hk-01", URL, LIMIT).await.unwrap().outcome,
            Outcome::Busy
        );
        assert_eq!(bus.diagnose_target(&url, LIMIT).await.unwrap(), Busy);
        pending.abort();
        assert!(pending.await.unwrap_err().is_cancelled());
        let mut buf = Vec::new();
        tokio::time::timeout(LIMIT, socket.read_to_end(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let report = bus
            .diagnose_target(&url, Duration::from_secs(1))
            .await
            .unwrap();
        let Attempted {
            stages,
            status: None,
            ..
        } = report
        else {
            panic!()
        };
        assert!(matches!(
            stages.as_slice(),
            [(Tcp, Completed(_)), (Http, Timeout(_))]
        ));
        handle.shutdown().await.unwrap();
    }
}
