//! Headless integration tests for A8: unified GeoData updater (`GeoDataDownloader`),
//! GitHub -> jsDelivr dual-source fallback, `<1 KiB` `.sha256sum` incremental skip,
//! SHA-256 tamper rejection, custom `geox-url` coordination, stopped-kernel updates,
//! `.pending` file-lock staging/application, `kv_meta` persistence, and
//! `allow_online_geo_download` gating.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use verve_core::compiler::CompilerPipeline;
use verve_core::config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigManager, KV_META_GEO_LAST_CHECKED, KV_META_GEO_LAST_RESULT, StateStore,
};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::{InMemoryAutoLaunchBackend, InMemorySystemProxyBackend};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, GEO_GEOSITE_DAT, GeoDataState,
    apply_pending_geo_updates, count_pending_geo_files, pending_geo_path,
};

#[derive(Clone, Default)]
struct NoopKernel;

impl ProxyKernel for NoopKernel {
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
        Ok(ProxyTopology {
            groups: Vec::new(),
            nodes: BTreeMap::new(),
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
        Ok(20)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot {
            rules: Vec::new(),
            providers: Vec::new(),
        })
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

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

struct MockGeoServer {
    base_url: String,
    sum_hits: Arc<AtomicUsize>,
    file_hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockGeoServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type MockRouteTable = Arc<std::sync::Mutex<BTreeMap<String, (u16, Vec<u8>)>>>;

async fn spawn_mock_geo_server(routes: MockRouteTable) -> MockGeoServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let sum_hits = Arc::new(AtomicUsize::new(0));
    let file_hits = Arc::new(AtomicUsize::new(0));
    let sum_hits_c = Arc::clone(&sum_hits);
    let file_hits_c = Arc::clone(&file_hits);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let routes = Arc::clone(&routes);
            let sum_hits = Arc::clone(&sum_hits_c);
            let file_hits = Arc::clone(&file_hits_c);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_owned();
                if path.ends_with(".sha256sum") {
                    sum_hits.fetch_add(1, Ordering::SeqCst);
                } else {
                    file_hits.fetch_add(1, Ordering::SeqCst);
                }
                let (status, body) = {
                    let guard = routes.lock().unwrap();
                    guard
                        .get(&path)
                        .cloned()
                        .unwrap_or_else(|| (404, b"not found".to_vec()))
                };
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Error",
                };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    MockGeoServer {
        base_url: format!("http://127.0.0.1:{}", addr.port()),
        sum_hits,
        file_hits,
        task,
    }
}

#[tokio::test]
async fn geodata_dual_source_fallback_sha256_skip_and_tamper_rejection() {
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);

    // Primary returns 500; mirror serves valid GeoSite.dat + checksum.
    let primary_routes = Arc::new(std::sync::Mutex::new(BTreeMap::from([
        ("/geosite.dat.sha256sum".to_owned(), (500, b"boom".to_vec())),
        ("/geosite.dat".to_owned(), (500, b"boom".to_vec())),
    ])));
    let primary = spawn_mock_geo_server(primary_routes).await;

    let valid_geosite = b"\x0A\x10valid-geosite-v1".to_vec();
    let valid_sum = format!("{}  geosite.dat\n", sha256_hex(&valid_geosite)).into_bytes();
    let mirror_routes = Arc::new(std::sync::Mutex::new(BTreeMap::from([
        ("/geosite.dat.sha256sum".to_owned(), (200, valid_sum)),
        ("/geosite.dat".to_owned(), (200, valid_geosite.clone())),
    ])));
    let mirror = spawn_mock_geo_server(Arc::clone(&mirror_routes)).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let runtime_dir = cfg_mgr.runtime_dir();
    // Seed an active.yaml referencing only GEOSITE so target selection picks GeoSite.dat.
    std::fs::write(
        runtime_dir.join("active.yaml"),
        "rules:\n  - GEOSITE,cn,DIRECT\n  - MATCH,PROXY\n",
    )
    .unwrap();

    let clock = Arc::new(AtomicI64::new(1_760_500_000));
    let clock_c = Arc::clone(&clock);
    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("geodata-fallback"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
            geo_data_sources: vec![primary.base_url.clone(), mirror.base_url.clone()],
            geo_clock: Some(Arc::new(move || clock_c.load(Ordering::SeqCst))),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Stopped-kernel manual update falls back from failing primary to mirror.
    assert!(!handle.snapshot().runtime.kernel_running);
    handle
        .bus()
        .update_geodata()
        .await
        .expect("stopped-kernel update succeeds via mirror");
    assert_eq!(
        std::fs::read(runtime_dir.join(GEO_GEOSITE_DAT.name)).unwrap(),
        valid_geosite
    );
    assert_eq!(mirror.sum_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mirror.file_hits.load(Ordering::SeqCst), 1);
    assert_eq!(handle.snapshot().runtime.geo_data, GeoDataState::Idle);

    // 2. Second update with identical upstream SHA-256 skips downloading the large file.
    clock.store(1_760_500_100, Ordering::SeqCst);
    handle
        .bus()
        .update_geodata()
        .await
        .expect("unchanged update skips file download");
    assert_eq!(mirror.sum_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        mirror.file_hits.load(Ordering::SeqCst),
        1,
        "matching .sha256sum must skip downloading geosite.dat"
    );

    // Verify kv_meta persistence of `geo:last_checked` and `geo:last_result`.
    let reopened_mgr = ConfigManager::open(dir.path()).unwrap();
    let store = reopened_mgr.open_state_store().unwrap();
    let (checked_raw, _) = store
        .get_kv_meta(KV_META_GEO_LAST_CHECKED)
        .unwrap()
        .expect("geo:last_checked stored");
    assert_eq!(checked_raw, "1760500100");
    let (result_raw, _) = store
        .get_kv_meta(KV_META_GEO_LAST_RESULT)
        .unwrap()
        .expect("geo:last_result stored");
    assert!(result_raw.contains("\"skipped_up_to_date\":1"));
    drop(store);

    // 3. Tampered payload fails SHA-256 verification and leaves the valid on-disk file intact.
    {
        let mut guard = mirror_routes.lock().unwrap();
        let bad_sum = format!("{}  geosite.dat\n", sha256_hex(b"\x0A\x10expected-v2")).into_bytes();
        guard.insert("/geosite.dat.sha256sum".to_owned(), (200, bad_sum));
        guard.insert(
            "/geosite.dat".to_owned(),
            (200, b"\x0A\x10tampered!".to_vec()),
        );
    }
    let err = handle
        .bus()
        .update_geodata()
        .await
        .expect_err("tampered payload must fail SHA-256 check");
    assert!(
        matches!(err, CoreError::GeoData(ref msg) if msg.contains("SHA-256 mismatch")),
        "expected SHA-256 mismatch error, got: {err:?}"
    );
    assert_eq!(
        std::fs::read(runtime_dir.join(GEO_GEOSITE_DAT.name)).unwrap(),
        valid_geosite,
        "valid local GeoSite.dat must remain intact after tamper rejection"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn geodata_custom_geox_url_respected_and_never_overwritten_with_default() {
    let default_routes = Arc::new(std::sync::Mutex::new(BTreeMap::from([
        (
            "/geosite.dat.sha256sum".to_owned(),
            (
                200,
                format!("{}  geosite.dat\n", sha256_hex(b"\x0Adefault")).into_bytes(),
            ),
        ),
        ("/geosite.dat".to_owned(), (200, b"\x0Adefault".to_vec())),
    ])));
    let default_server = spawn_mock_geo_server(default_routes).await;

    let custom_bytes = b"\x0A\x12custom-loyalsoldier-geosite".to_vec();
    let custom_routes = Arc::new(std::sync::Mutex::new(BTreeMap::from([(
        "/custom-geosite.dat".to_owned(),
        (200, custom_bytes.clone()),
    )])));
    let custom_server = spawn_mock_geo_server(custom_routes).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let runtime_dir = cfg_mgr.runtime_dir();
    std::fs::write(
        runtime_dir.join("active.yaml"),
        format!(
            "geox-url:\n  geosite: {}/custom-geosite.dat\nrules:\n  - GEOSITE,cn,DIRECT\n  - MATCH,PROXY\n",
            custom_server.base_url
        ),
    )
    .unwrap();

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("geodata-custom-geox"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
            geo_data_sources: vec![default_server.base_url.clone()],
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    handle
        .bus()
        .update_geodata()
        .await
        .expect("custom geox-url update succeeds");
    assert_eq!(
        std::fs::read(runtime_dir.join(GEO_GEOSITE_DAT.name)).unwrap(),
        custom_bytes
    );
    assert_eq!(custom_server.file_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        default_server.sum_hits.load(Ordering::SeqCst),
        0,
        "default meta-rules-dat source must not overwrite custom geox-url"
    );
    assert_eq!(default_server.file_hits.load(Ordering::SeqCst), 0);

    handle.shutdown().await.unwrap();
}

async fn wait_for_scheduled_result(store: &StateStore, expected: i64) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some((raw, timestamp)) = store.get_kv_meta(KV_META_GEO_LAST_RESULT).unwrap()
            && timestamp == expected
        {
            let result: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(result["automatic"], true);
            assert_eq!(result["ok"], true, "{result}");
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for scheduled GeoData result at {expected}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn geodata_allow_online_gate_scheduled_check_and_pending_apply() {
    let valid_geosite = b"\x0A\x10scheduled-geosite".to_vec();
    let valid_sum = format!("{}  geosite.dat\n", sha256_hex(&valid_geosite)).into_bytes();
    let routes = Arc::new(std::sync::Mutex::new(BTreeMap::from([
        ("/geosite.dat.sha256sum".to_owned(), (200, valid_sum)),
        ("/geosite.dat".to_owned(), (200, valid_geosite.clone())),
    ])));
    let server = spawn_mock_geo_server(routes).await;

    // 1. With `allow_online_geo_download = false` (default), scheduled checks make ZERO network requests.
    let dir_off = tempfile::tempdir().expect("tempdir");
    let cfg_off = ConfigManager::open(dir_off.path()).expect("config manager");
    std::fs::write(
        cfg_off.runtime_dir().join("active.yaml"),
        "rules:\n  - GEOSITE,cn,DIRECT\n",
    )
    .unwrap();
    let mut handle_off = AppCoordinator::spawn(
        cfg_off,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("geodata-gate-off"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
            geo_data_sources: vec![server.base_url.clone()],
            allow_online_geo_download: false,
            bootstrap_settle_timeout_override: Some(Duration::from_millis(20)),
            initial_geo_update_delay_override: Some(Duration::from_millis(20)),
            auto_update_tick_interval_override: Some(Duration::from_millis(20)),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        server.sum_hits.load(Ordering::SeqCst),
        0,
        "allow_online_geo_download=false must never make background requests"
    );
    handle_off.shutdown().await.unwrap();

    // 2. With `allow_online_geo_download = true`, scheduled check runs once after bootstrap settles,
    //    records `geo:last_checked`, and does not re-check until 7 days elapse.
    let dir_on = tempfile::tempdir().expect("tempdir");
    let cfg_on = ConfigManager::open(dir_on.path()).expect("config manager");
    let runtime_dir = cfg_on.runtime_dir();
    std::fs::write(
        runtime_dir.join("active.yaml"),
        "rules:\n  - GEOSITE,cn,DIRECT\n",
    )
    .unwrap();
    // Pre-stage a valid `.pending` file to verify startup state detection + `apply_pending_geo_updates`.
    let pending_bytes = b"\x0A\x10pending-replacement".to_vec();
    std::fs::write(
        pending_geo_path(&runtime_dir, &GEO_GEOSITE_DAT),
        &pending_bytes,
    )
    .unwrap();
    assert_eq!(count_pending_geo_files(&runtime_dir), 1);

    const FIRST: i64 = 1_760_600_000;
    const NEXT: i64 = FIRST + 7 * 86_400;
    let store = cfg_on.open_state_store().unwrap();
    let clock = Arc::new(AtomicI64::new(FIRST));
    let early_ticks = Arc::new(AtomicUsize::new(0));
    let ticks = Arc::clone(&early_ticks);
    let clock_c = Arc::clone(&clock);
    let mut handle_on = AppCoordinator::spawn(
        cfg_on,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("geodata-gate-on"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
            geo_data_sources: vec![server.base_url.clone()],
            allow_online_geo_download: true,
            bootstrap_settle_timeout_override: Some(Duration::from_millis(20)),
            initial_geo_update_delay_override: Some(Duration::from_millis(20)),
            auto_update_tick_interval_override: Some(Duration::from_millis(20)),
            geo_clock: Some(Arc::new(move || {
                let now = clock_c.load(Ordering::SeqCst);
                if now == NEXT - 1 {
                    ticks.fetch_add(1, Ordering::SeqCst);
                }
                now
            })),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // Completion sets the interval anchor after the checksum and file requests.
    let first = wait_for_scheduled_result(&store, FIRST).await;
    assert_eq!(first["updated"], 1);
    assert_eq!(server.file_hits.load(Ordering::SeqCst), 1);

    // Let the coordinator evaluate the interval before advancing to the exact boundary.
    clock.store(NEXT - 1, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(3);
    while early_ticks.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "waiting for pre-deadline ticks");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        server.sum_hits.load(Ordering::SeqCst),
        1,
        "scheduled check must not repeat before 7 days elapse"
    );

    clock.store(NEXT, Ordering::SeqCst);
    let second = wait_for_scheduled_result(&store, NEXT).await;
    assert_eq!(second["skipped_up_to_date"], 1);
    assert_eq!(server.sum_hits.load(Ordering::SeqCst), 2);
    assert_eq!(server.file_hits.load(Ordering::SeqCst), 1);

    // Verify SetGeoAutoUpdateIntervalDays persists and validates.
    handle_on
        .bus()
        .set_geo_auto_update_interval_days(0)
        .await
        .expect("disable auto geo updates");
    assert_eq!(
        handle_on
            .snapshot()
            .settings
            .syncable
            .geo_auto_update_interval_days,
        0
    );

    handle_on.shutdown().await.unwrap();

    // Verify `apply_pending_geo_updates` replaces live file from a staged `.pending` file.
    std::fs::write(
        pending_geo_path(&runtime_dir, &GEO_GEOSITE_DAT),
        &pending_bytes,
    )
    .unwrap();
    assert_eq!(apply_pending_geo_updates(&runtime_dir), 1);
    assert_eq!(
        std::fs::read(runtime_dir.join(GEO_GEOSITE_DAT.name)).unwrap(),
        pending_bytes
    );
}
