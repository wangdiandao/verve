//! Headless integration tests for B4: conditional HTTP caching (`ETag` / `Last-Modified` -> `304`
//! in `state.db` `kv_meta` locked at schema v1), 302 redirect name preservation, cold-boot
//! `initial_bootstrap_settled` gating for due profile updates, sanitized `FetchDiagnostics`, and
//! share-link node count + `&flag=clash` helpers.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use verve_core::compiler::CompilerPipeline;
use verve_core::config::{
    CURRENT_STATE_DB_SCHEMA_VERSION, ConfigManager, KV_META_SUB_HTTP_PREFIX, ProfileEntry,
    ProfileSource,
};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor,
    KernelCapabilities, KernelError, KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology,
    RemoteKernelStatus, RemoteServiceInfo, RuleSnapshot, ServiceIpcClient, TelemetryKind,
    TelemetryStream,
};
use verve_core::sys::{InMemorySystemProxyBackend, SystemProxyState, WindowsServiceScmState};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, FetchOptions, FetchRoute, FetchedSubscription,
    FetchedSubscriptionDetails, ReqwestSubscriptionFetcher, SubscriptionFetcher,
    append_clash_flag_param, count_share_links, is_share_links_subscription_error,
    validate_remote_profile_yaml,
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
        Ok(25)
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

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn conditional_fetch_etag_and_last_modified_304_preserves_yaml_and_keeps_state_db_v1() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let captured_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_c = Arc::clone(&captured_requests);

    let server = tokio::spawn(async move {
        // Request 1: Initial import -> 200 OK with ETag + Last-Modified + usage.
        let (mut s1, _) = listener.accept().await.expect("accept 1");
        let req1 = read_http_request(&mut s1).await;
        captured_c.lock().unwrap().push(req1);
        let body1 = "proxies:\n  - { name: node-v1, type: direct }\nrules:\n  - MATCH,DIRECT\n";
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/yaml; charset=utf-8\r\n\
             ETag: \"v1-etag\"\r\n\
             Last-Modified: Wed, 21 Oct 2025 07:28:00 GMT\r\n\
             subscription-userinfo: upload=10; download=20; total=100; expire=2000000000\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body1}",
            body1.len()
        );
        s1.write_all(resp1.as_bytes()).await.unwrap();
        drop(s1);

        // Request 2: Conditional refresh -> 304 Not Modified with updated usage.
        let (mut s2, _) = listener.accept().await.expect("accept 2");
        let req2 = read_http_request(&mut s2).await;
        captured_c.lock().unwrap().push(req2);
        let resp2 = "HTTP/1.1 304 Not Modified\r\n\
             ETag: \"v1-etag\"\r\n\
             subscription-userinfo: upload=50; download=60; total=100; expire=2000000000\r\n\
             Connection: close\r\n\r\n";
        s2.write_all(resp2.as_bytes()).await.unwrap();
        drop(s2);

        // Request 3: Local YAML missing -> unconditional 200 OK with node-v2.
        let (mut s3, _) = listener.accept().await.expect("accept 3");
        let req3 = read_http_request(&mut s3).await;
        captured_c.lock().unwrap().push(req3);
        let body3 = "proxies:\n  - { name: node-v2, type: direct }\nrules:\n  - MATCH,DIRECT\n";
        let resp3 = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/yaml; charset=utf-8\r\n\
             ETag: \"v2-etag\"\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body3}",
            body3.len()
        );
        s3.write_all(resp3.as_bytes()).await.unwrap();
        drop(s3);

        // Request 4: After URL edit -> unconditional 200 OK on new URL.
        let (mut s4, _) = listener.accept().await.expect("accept 4");
        let req4 = read_http_request(&mut s4).await;
        captured_c.lock().unwrap().push(req4);
        let body4 = "proxies:\n  - { name: node-v3, type: direct }\nrules:\n  - MATCH,DIRECT\n";
        let resp4 = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/yaml; charset=utf-8\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body4}",
            body4.len()
        );
        s4.write_all(resp4.as_bytes()).await.unwrap();
        drop(s4);
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");
    let profiles_dir = cfg_mgr.profiles_dir();
    let state_db_path = dir.path().join("state.db");

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b4-cond-fetch"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let url1 = format!("http://{addr}/sub.yaml?token=SECRET_TOKEN_XYZ");
    let entry = handle
        .bus()
        .import_remote_profile(url1.clone(), Some("CondSub".into()))
        .await
        .expect("import remote profile");

    // Verify state.db stays locked at schema v1 and kv_meta holds sub_http:<id> without raw token.
    {
        let store = verve_core::config::StateStore::open(&state_db_path).expect("open state.db");
        assert_eq!(store.schema_version().unwrap(), 1);
        assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);
        let key = format!("{KV_META_SUB_HTTP_PREFIX}{}", entry.id);
        let (raw, _) = store
            .get_kv_meta(&key)
            .expect("get_kv_meta")
            .expect("sub_http kv_meta entry must exist");
        assert!(raw.contains("v1-etag"), "expected etag in kv_meta: {raw}");
        assert!(
            raw.contains("Wed, 21 Oct 2025 07:28:00 GMT"),
            "expected last_modified in kv_meta: {raw}"
        );
        assert!(
            !raw.contains("SECRET_TOKEN_XYZ"),
            "kv_meta must not store raw secret subscription tokens: {raw}"
        );
    }

    // Request 2: refresh hits 304 Not Modified -> keeps node-v1 YAML, updates usage & diagnostics.
    handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect("304 refresh should succeed");
    let yaml_after_304 = std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    assert!(yaml_after_304.contains("node-v1"));
    let snap = handle.snapshot();
    let usage = snap.profiles.usages.get(&entry.id).expect("usage");
    assert_eq!(usage.upload_bytes, 50);
    assert_eq!(usage.download_bytes, 60);
    let diag = snap
        .profiles
        .last_fetch_diagnostics
        .get(&entry.id)
        .expect("fetch diagnostics");
    assert!(diag.not_modified);
    assert_eq!(diag.used_route, Some(FetchRoute::Direct));
    assert_eq!(diag.attempts.len(), 1);

    // Request 3: deleting local YAML skips conditional headers so server returns full 200 OK.
    std::fs::remove_file(profiles_dir.join(&entry.file_name)).unwrap();
    handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect("refresh after missing yaml should succeed");
    let yaml_after_restore = std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    assert!(yaml_after_restore.contains("node-v2"));
    assert!(
        !handle
            .snapshot()
            .profiles
            .last_fetch_diagnostics
            .get(&entry.id)
            .expect("diag")
            .not_modified
    );

    // Editing URL invalidates sub_http:<id> in kv_meta and clears last_fetch_diagnostics.
    let url2 = format!("http://{addr}/sub-v2.yaml?token=NEW_TOKEN");
    handle
        .bus()
        .update_profile_meta(
            entry.id.clone(),
            "CondSub",
            Some(url2),
            None,
            false,
            None,
            None,
            false,
        )
        .await
        .expect("update profile url");
    {
        let store = verve_core::config::StateStore::open(&state_db_path).expect("open state.db");
        let key = format!("{KV_META_SUB_HTTP_PREFIX}{}", entry.id);
        assert!(
            store.get_kv_meta(&key).unwrap().is_none(),
            "changing URL must invalidate sub_http kv_meta"
        );
    }
    assert!(
        !handle
            .snapshot()
            .profiles
            .last_fetch_diagnostics
            .contains_key(&entry.id),
        "changing URL must clear stale last_fetch_diagnostics"
    );

    // Request 4: refresh on new URL sends no stale conditional headers.
    handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect("refresh on new url");
    let yaml_after_url_change =
        std::fs::read_to_string(profiles_dir.join(&entry.file_name)).unwrap();
    assert!(yaml_after_url_change.contains("node-v3"));

    // Deleting profile removes last_fetch_diagnostics and kv_meta entry.
    handle
        .bus()
        .delete_profile(entry.id.clone())
        .await
        .expect("delete profile");
    assert!(
        !handle
            .snapshot()
            .profiles
            .last_fetch_diagnostics
            .contains_key(&entry.id)
    );

    handle.shutdown().await.expect("shutdown");
    server.await.expect("server");

    let reqs = captured_requests.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    let req2_lower = reqs[1].to_ascii_lowercase();
    assert!(
        req2_lower.contains("if-none-match: \"v1-etag\""),
        "request 2 must send If-None-Match: {}",
        reqs[1]
    );
    assert!(
        req2_lower.contains("if-modified-since: wed, 21 oct 2025 07:28:00 gmt"),
        "request 2 must send If-Modified-Since: {}",
        reqs[1]
    );
    let req3_lower = reqs[2].to_ascii_lowercase();
    assert!(
        !req3_lower.contains("if-none-match:") && !req3_lower.contains("if-modified-since:"),
        "request 3 (missing local YAML) must skip conditional headers: {}",
        reqs[2]
    );
    let req4_lower = reqs[3].to_ascii_lowercase();
    assert!(
        !req4_lower.contains("if-none-match:") && !req4_lower.contains("if-modified-since:"),
        "request 4 (after URL edit) must skip stale conditional headers: {}",
        reqs[3]
    );
}

#[tokio::test]
async fn redirect_302_preserves_initial_content_disposition_and_falls_back_to_original_url() {
    let fetcher = ReqwestSubscriptionFetcher::new();

    // Case A: Hop 0 has valid Content-Disposition; Hop 1 CDN sends empty Content-Disposition: attachment.
    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let addr_a = listener_a.local_addr().expect("addr A");
    let server_a = tokio::spawn(async move {
        let (mut s0, _) = listener_a.accept().await.unwrap();
        let _ = read_http_request(&mut s0).await;
        let hop0 = format!(
            "HTTP/1.1 302 Found\r\n\
             Location: http://{addr_a}/cdn/9f8e7d6c5b4a.yaml\r\n\
             Content-Disposition: attachment; filename=\"PanelName.yaml\"\r\n\
             Connection: close\r\n\r\n"
        );
        s0.write_all(hop0.as_bytes()).await.unwrap();
        drop(s0);

        let (mut s1, _) = listener_a.accept().await.unwrap();
        let _ = read_http_request(&mut s1).await;
        let body = "proxies: []\nrules: []\n";
        let hop1 = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Disposition: attachment\r\n\
             ETag: \"cdn-etag\"\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        s1.write_all(hop1.as_bytes()).await.unwrap();
        drop(s1);
    });

    let details_a = fetcher
        .fetch_detailed_with_options(
            &format!("http://{addr_a}/MyAirportSub?token=SECRET"),
            &FetchOptions::default(),
        )
        .await
        .expect("case A fetch");
    server_a.await.unwrap();
    assert_eq!(
        details_a.subscription.suggested_name.as_deref(),
        Some("PanelName")
    );
    assert_eq!(details_a.redirect_hops, 1);
    assert_eq!(details_a.etag.as_deref(), Some("\"cdn-etag\""));

    // Case B: Neither hop sets profile-title or content-disposition; fallback uses original URL
    // name instead of final CDN hash path.
    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let addr_b = listener_b.local_addr().expect("addr B");
    let server_b = tokio::spawn(async move {
        let (mut s0, _) = listener_b.accept().await.unwrap();
        let _ = read_http_request(&mut s0).await;
        let hop0 = format!(
            "HTTP/1.1 302 Found\r\n\
             Location: http://{addr_b}/oss/f0e1d2c3b4a5.yaml\r\n\
             Connection: close\r\n\r\n"
        );
        s0.write_all(hop0.as_bytes()).await.unwrap();
        drop(s0);

        let (mut s1, _) = listener_b.accept().await.unwrap();
        let _ = read_http_request(&mut s1).await;
        let body = "proxies: []\nrules: []\n";
        let hop1 = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        s1.write_all(hop1.as_bytes()).await.unwrap();
        drop(s1);
    });

    let details_b = fetcher
        .fetch_detailed_with_options(
            &format!("http://{addr_b}/MyOriginalSub.yaml?token=SECRET"),
            &FetchOptions::default(),
        )
        .await
        .expect("case B fetch");
    server_b.await.unwrap();
    assert_eq!(
        details_b.subscription.suggested_name.as_deref(),
        Some("MyOriginalSub")
    );
    assert_eq!(details_b.redirect_hops, 1);
}

struct FallbackTestFetcher {
    fail_all: Arc<std::sync::atomic::AtomicBool>,
}

impl SubscriptionFetcher for FallbackTestFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async { Err(CoreError::Subscription("unused".into())) })
    }

    fn fetch_detailed_with_options<'a>(
        &'a self,
        _url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
    {
        let route = options.route();
        let fail_all = self.fail_all.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail_all || route == FetchRoute::Direct {
                return Err(CoreError::Subscription(
                    "HTTP request failed for https://alice:superpass@sub.example.com/api?token=LEAK_ME_123: connection reset".into(),
                ));
            }
            Ok(FetchedSubscriptionDetails {
                subscription: FetchedSubscription {
                    raw_yaml: "proxies:\n  - { name: via-sysproxy, type: direct }\nrules:\n  - MATCH,DIRECT\n".into(),
                    suggested_name: Some("FallbackSub".into()),
                    usage: None,
                },
                update_interval_mins: None,
                web_page_url: None,
                not_modified: false,
                etag: None,
                last_modified: None,
                redirect_hops: 2,
            })
        })
    }
}

#[tokio::test]
async fn route_fallback_populates_sanitized_fetch_diagnostics_in_slice_and_diagnostic_bundle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    let sysproxy = Arc::new(InMemorySystemProxyBackend::new_detailed(SystemProxyState {
        enable: true,
        host: "127.0.0.1".into(),
        port: 19999,
        bypass: String::new(),
        ..Default::default()
    }));

    let fail_all = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fetcher = Arc::new(FallbackTestFetcher {
        fail_all: Arc::clone(&fail_all),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b4-diag"),
            system_proxy_backend: Some(sysproxy),
            subscription_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    let entry = handle
        .bus()
        .import_remote_profile(
            "https://alice:superpass@sub.example.com/api?token=LEAK_ME_123",
            Some("FallbackSub".into()),
        )
        .await
        .expect("import via system proxy fallback");

    let diag = handle
        .snapshot()
        .profiles
        .last_fetch_diagnostics
        .get(&entry.id)
        .cloned()
        .expect("last_fetch_diagnostics populated");
    assert_eq!(diag.used_route, Some(FetchRoute::SystemProxy));
    assert_eq!(diag.redirect_hops, 2);
    assert_eq!(diag.attempts.len(), 2);
    assert_eq!(diag.attempts[0].route, FetchRoute::Direct);
    assert!(!diag.attempts[0].succeeded);
    let err0 = diag.attempts[0].error.as_deref().expect("sanitized error");
    assert!(
        err0.contains("<redacted>"),
        "error should redact URL: {err0}"
    );
    assert!(!err0.contains("LEAK_ME_123"));
    assert!(!err0.contains("superpass"));
    assert_eq!(diag.attempts[1].route, FetchRoute::SystemProxy);
    assert!(diag.attempts[1].succeeded);

    // DiagnosticPreview / system-info.json includes sanitized profile_fetch_diagnostics.
    let preview = handle
        .bus()
        .build_diagnostic_preview()
        .await
        .expect("build diagnostic preview");
    assert!(!preview.system_info_json.contains("LEAK_ME_123"));
    assert!(!preview.system_info_json.contains("superpass"));
    let json: serde_json::Value =
        serde_json::from_str(&preview.system_info_json).expect("valid system-info.json");
    assert_eq!(
        json["profile_fetch_diagnostics"][&entry.id]["used_route"],
        "system_proxy"
    );
    assert_eq!(
        json["profile_fetch_diagnostics"][&entry.id]["redirect_hops"],
        2
    );

    // Total failure across all routes populates both last_fetch_diagnostics and refresh_failures.
    fail_all.store(true, Ordering::SeqCst);
    let _ = handle
        .bus()
        .refresh_profile(entry.id.clone())
        .await
        .expect_err("all routes failing must return Err");
    let snap = handle.snapshot();
    let failed_diag = snap
        .profiles
        .last_fetch_diagnostics
        .get(&entry.id)
        .expect("failed diag");
    assert_eq!(failed_diag.used_route, None);
    assert_eq!(failed_diag.attempts.len(), 2);
    let failure = snap
        .profiles
        .refresh_failures
        .get(&entry.id)
        .expect("refresh failure");
    assert_eq!(failure.diagnostics.as_ref(), Some(failed_diag));

    handle.shutdown().await.expect("shutdown");
}

#[test]
fn share_link_detection_reports_node_count_and_append_clash_flag_helper() {
    let plain = "ss://YWVzLTEyOC1nY206cGFzcw@1.1.1.1:443#A\nvmess://eyJ2IjoiMiJ9\ntrojan://pw@2.2.2.2:443#C\n";
    assert_eq!(count_share_links(plain), 3);
    let err = validate_remote_profile_yaml(plain).expect_err("plain share links must fail");
    assert!(is_share_links_subscription_error(&err));
    assert!(
        err.to_string().contains("detected 3 node(s)"),
        "expected detected node count in error: {err}"
    );

    // Base64-encoded 2 share links:
    // "ss://abc@1.1.1.1:443\ntrojan://def@2.2.2.2:443\n"
    let b64 = "c3M6Ly9hYmNAMSwxLjEuMTo0NDMKdHJvamFuOi8vZGVmQDIuMi4yLjI6NDQzCg==";
    assert_eq!(count_share_links(b64), 2);
    let err_b64 = validate_remote_profile_yaml(b64).expect_err("base64 share links must fail");
    assert!(is_share_links_subscription_error(&err_b64));
    assert!(
        err_b64.to_string().contains("detected 2 node(s)"),
        "expected detected node count in base64 error: {err_b64}"
    );

    assert_eq!(
        append_clash_flag_param("https://sub.example.com/api").as_deref(),
        Some("https://sub.example.com/api?flag=clash")
    );
    assert_eq!(
        append_clash_flag_param("https://sub.example.com/api?token=abc#frag").as_deref(),
        Some("https://sub.example.com/api?token=abc&flag=clash#frag")
    );
    assert_eq!(
        append_clash_flag_param("https://sub.example.com/api?token=abc&flag=clash"),
        None
    );
    assert_eq!(
        append_clash_flag_param("https://sub.example.com/api?token=abc&FLAG=meta"),
        None
    );
    assert_eq!(
        append_clash_flag_param("https://sub.example.com/api?token=abc&target=clash"),
        None
    );
    assert_eq!(append_clash_flag_param("ftp://sub.example.com/api"), None);
}

struct DelayedBootServiceIpc {
    fail_attempts: usize,
    attempts: AtomicUsize,
    running: AtomicBool,
    pid: AtomicU32,
}

impl DelayedBootServiceIpc {
    fn new(fail_attempts: usize) -> Self {
        Self {
            fail_attempts,
            attempts: AtomicUsize::new(0),
            running: AtomicBool::new(false),
            pid: AtomicU32::new(4242),
        }
    }

    fn not_found_err() -> KernelError {
        KernelError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "simulated cold-boot ERROR_FILE_NOT_FOUND",
        ))
    }
}

impl ServiceIpcClient for DelayedBootServiceIpc {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if self.attempts.load(Ordering::SeqCst) < self.fail_attempts {
                self.attempts.fetch_add(1, Ordering::SeqCst);
                return Err(Self::not_found_err());
            }
            let pid = self.pid.fetch_add(1, Ordering::SeqCst) + 1;
            self.running.store(true, Ordering::SeqCst);
            Ok(pid)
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
            if !running {
                let prev = self.attempts.fetch_add(1, Ordering::SeqCst);
                if prev < self.fail_attempts {
                    return Err(Self::not_found_err());
                }
            }
            Ok(RemoteKernelStatus {
                running,
                pid: running.then(|| self.pid.load(Ordering::SeqCst)),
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

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if self.attempts.load(Ordering::SeqCst) < self.fail_attempts {
                return Err(Self::not_found_err());
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteServiceInfo {
                status: RemoteKernelStatus {
                    running,
                    pid: running.then(|| self.pid.load(Ordering::SeqCst)),
                    ctrl_endpoint: None,
                },
                protocol_version: Some(1),
                service_version: Some(env!("CARGO_PKG_VERSION").into()),
                supports_stage_runtime: true,
                supports_graceful_stop: true,
                ..RemoteServiceInfo::default()
            })
        })
    }
}

#[tokio::test]
async fn device_grant_tracks_exact_source_and_only_migrates_active_scope_once() {
    const RAW: &str =
        "listeners: [{name: requested, type: http, port: 18001}]\nrules: [\"MATCH,DIRECT\"]\n";
    for legacy_match in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        let mut settings = manager.load_syncable().unwrap();
        let id = "review".to_string();
        let url = "https://example.com/test?token=private";
        let filename = "review.yaml";
        let profile = ProfileEntry {
            id: id.clone(),
            name: "Review".into(),
            source: ProfileSource::Remote {
                url: url.to_owned(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            file_name: filename.into(),
            merge_file_name: None,
            script_file_name: None,
        };
        manager.write_profile_yaml(filename, RAW).unwrap();
        settings.profiles.push(profile);
        settings.active_profile_id = Some(id.clone());
        manager.save_syncable(&settings).unwrap();
        let path = manager.profiles_dir().join(filename);
        std::fs::create_dir_all(manager.runtime_dir()).unwrap();
        let active_path = manager.active_yaml_path();
        std::fs::write(
            &active_path,
            if legacy_match {
                RAW.to_owned()
            } else {
                RAW.replace("18001", "18002")
            },
        )
        .unwrap();
        let spawn = |manager| {
            AppCoordinator::spawn(
                manager,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(NoopKernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("inbound-review"),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let mut handle = spawn(manager);
        let bus = handle.bus();
        let request = bus.review_inbounds(id.clone()).await.unwrap().unwrap();
        assert_eq!(
            (request.listeners, request.tunnels, request.allowed),
            (1, 0, legacy_match)
        );
        assert!(!format!("{request:?}").contains("private"));
        let confirmed = bus.set_inbound_grant(request, true).await.unwrap();
        let rendered = bus
            .preview_compile(Some(id.clone()), None)
            .await
            .unwrap()
            .compiled_yaml
            .unwrap();
        assert!(rendered.contains("requested"));
        let db = verve_core::config::StateStore::open(&dir.path().join("state.db")).unwrap();
        let key = format!("{}{id}", verve_core::config::KV_META_INBOUND_PREFIX);
        let (stored, _) = db.get_kv_meta(&key).unwrap().unwrap();
        assert!(!stored.contains("private"));
        assert!(!stored.contains("18001"));
        let updated = RAW.replace("18001", "18101");
        std::fs::write(&path, &updated).unwrap();
        let draft = bus.preview_compile(Some(id.clone()), None).await.unwrap();
        assert!(!draft.compiled_yaml.unwrap().contains("requested"));
        assert!(
            draft
                .logs
                .iter()
                .any(|entry| entry.stage == "inbound-policy")
        );
        assert!(matches!(
            bus.set_inbound_grant(confirmed, false).await,
            Err(CoreError::InboundReviewChanged)
        ));
        let current = bus.review_inbounds(id.clone()).await.unwrap().unwrap();
        assert!(!current.allowed);
        bus.set_inbound_grant(current, true).await.unwrap();
        bus.update_profile_meta(
            id.clone(),
            "Review",
            Some("https://example.com/other".into()),
            None,
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert!(db.get_kv_meta(&key).unwrap().is_none());
        let current = bus.review_inbounds(id.clone()).await.unwrap().unwrap();
        assert!(!current.allowed);
        let confirmed = bus.set_inbound_grant(current, true).await.unwrap();
        bus.set_inbound_grant(confirmed, false).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
        handle.shutdown().await.unwrap();
        drop(handle);
        std::fs::write(active_path, &updated).unwrap();
        let mut second = spawn(ConfigManager::open(dir.path()).unwrap());
        let current = second
            .bus()
            .review_inbounds(id.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(!current.allowed);
        second.bus().set_inbound_grant(current, true).await.unwrap();
        db.remove_profile_metadata(&id).unwrap();
        assert!(db.get_kv_meta(&key).unwrap().is_none());
        second.shutdown().await.unwrap();
    }
}

struct CountingFetcher {
    yaml: &'static str,
    calls: Arc<AtomicUsize>,
}

impl SubscriptionFetcher for CountingFetcher {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(FetchedSubscription {
                raw_yaml: self.yaml.into(),
                suggested_name: Some("BootSub".into()),
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn cold_boot_gate_delays_due_profile_auto_update_until_bootstrap_settled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_mgr = ConfigManager::open(dir.path()).expect("config manager");

    // Seed a due remote profile and enable Service Mode so boot_service_retry holds
    // initial_bootstrap_settled = false while the service pipe is coming up.
    let mut syncable = cfg_mgr.load_syncable().unwrap();
    let entry = ProfileEntry {
        id: "boot-sub".into(),
        name: "BootSub".into(),
        source: ProfileSource::Remote {
            url: "https://boot.example.com/sub.yaml".into(),
            update_interval_mins: Some(60),
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        },
        file_name: "boot-sub.yaml".into(),
        merge_file_name: None,
        script_file_name: None,
    };
    cfg_mgr
        .write_profile_yaml(
            &entry.file_name,
            "proxies:\n  - { name: initial, type: direct }\nrules:\n  - MATCH,DIRECT\n",
        )
        .unwrap();
    syncable.profiles.push(entry.clone());
    syncable.active_profile_id = Some(entry.id.clone());
    cfg_mgr.save_syncable(&syncable).unwrap();

    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let dummy_bin = dir.path().join("mihomo.exe");
    std::fs::write(&dummy_bin, b"dummy").unwrap();

    let ipc = Arc::new(DelayedBootServiceIpc::new(2));
    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let fetcher = Arc::new(CountingFetcher {
        yaml: "proxies:\n  - { name: booted, type: direct }\nrules:\n  - MATCH,DIRECT\n",
        calls: Arc::clone(&fetch_calls),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe://b4-cold-boot",
        )),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("b4-cold-boot"),
            kernel_binary_path: Some(dummy_bin),
            auto_start_on_boot: true,
            service_ipc_client: Some(Arc::clone(&ipc) as Arc<dyn ServiceIpcClient>),
            boot_service_scm_probe: Some(Arc::new(|| {
                Some((
                    WindowsServiceScmState::StartPending,
                    Duration::from_secs(10),
                ))
            })),
            boot_service_retry_delays_override: Some(vec![
                Duration::from_millis(80),
                Duration::from_millis(80),
            ]),
            initial_profile_update_delay_override: Some(Duration::from_millis(60)),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            subscription_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // While boot_service_retry is still running, initial_bootstrap_settled is false and no due
    // profile refresh has started yet.
    assert!(!handle.is_initial_bootstrap_settled());
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 0);

    // Wait for initial_bootstrap_settled to resolve.
    let mut settled_rx = handle.subscribe_initial_bootstrap_settled();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !*settled_rx.borrow() {
            settled_rx.changed().await.expect("settled channel open");
        }
    })
    .await
    .expect("initial_bootstrap_settled should resolve");

    // Shortly after settlement + 60 ms stagger, the due profile auto-update fires.
    tokio::time::timeout(Duration::from_secs(3), async {
        while fetch_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("due profile auto-update should fire after initial_bootstrap_settled + stagger");

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn preview_is_read_only_single_use_and_rejects_stale_confirmations() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/profile?token=private_token",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        for version in 1..=4 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let req = read_http_request(&mut socket).await;
            if version > 1 {
                assert!(req.to_lowercase().contains("if-none-match: \"v1\""));
            }
            let body = format!(
                "listeners: [{{name: test, type: http, port: 1800{version}}}]\nproxies:\n  - {{ name: node-{version}, type: direct }}\nproxy-groups:\n  - {{ name: Auto, type: select, proxies: [node-{version}] }}\nrules:\n  - MATCH,Auto\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/yaml\r\nETag: \"v{version}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let profiles = manager.profiles_dir();
    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("preview-test"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();
    let bus = handle.bus();
    let entry = bus
        .import_remote_profile(url, Some("Preview".into()))
        .await
        .unwrap();
    let path = profiles.join(&entry.file_name);
    let original = std::fs::read(&path).unwrap();
    let cancelled = bus.preview_refresh(entry.id.clone()).await.unwrap();
    assert!(!format!("{cancelled:?}").contains("private_token"));
    drop(cancelled);
    let stale = bus.preview_refresh(entry.id.clone()).await.unwrap();
    let current = bus.preview_refresh(entry.id.clone()).await.unwrap();
    assert_eq!(current.changes.proxies.added_names, ["node-4"]);
    assert_eq!(current.changes.proxies.removed_names, ["node-1"]);
    assert_eq!(current.changes.groups.modified, 1);
    assert!(current.changes.pending_inbounds);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    server.await.unwrap();
    bus.apply_refresh(current).await.unwrap();
    assert!(bus.apply_refresh(stale).await.is_err());
    assert!(std::fs::read_to_string(&path).unwrap().contains("node-4"));
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn subscription_history_restores_current_source_and_resumes_on_manual_refresh() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/history", server.local_addr().unwrap());
    let requests = tokio::spawn(async move {
        for version in [1, 2, 2, 3] {
            let (mut socket, _) = server.accept().await.unwrap();
            let request = read_http_request(&mut socket).await;
            if version == 3 {
                assert!(!request.to_ascii_lowercase().contains("if-none-match"));
            }
            let body = format!(
                "listeners: [{{name: requested, type: http, port: 1800{version}}}]\nproxies:\n  - {{ name: v{version}, type: direct }}\nrules: [\"MATCH,DIRECT\"]\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/yaml\r\nETag: \"version{version}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let spawn = || {
        AppCoordinator::spawn(
            ConfigManager::open(dir.path()).unwrap(),
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("history-test"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let mut handle = spawn();
    let bus = handle.bus();
    let entry = bus
        .import_remote_profile(url, Some("History".into()))
        .await
        .unwrap();
    let id = entry.id;
    let file = dir.path().join("profiles").join(entry.file_name);
    let old = std::fs::read(&file).unwrap();
    bus.refresh_profile(id.clone()).await.unwrap();
    bus.refresh_profile(id.clone()).await.unwrap();
    let current = bus.review_inbounds(id.clone()).await.unwrap().unwrap();
    assert!(bus.set_inbound_grant(current, true).await.unwrap().allowed);
    let history = bus.subscription_history(id.clone()).await.unwrap();
    assert!(!history.paused);
    assert_eq!(history.revisions.len(), 1);
    assert_eq!(history.revisions[0].bytes, old.len() as u64);
    assert!(
        bus.restore_subscription_revision(id.clone(), i64::MAX)
            .await
            .is_err()
    );
    assert_ne!(std::fs::read(&file).unwrap(), old);
    bus.restore_subscription_revision(id.clone(), history.revisions[0].id)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), old);
    assert!(
        !bus.review_inbounds(id.clone())
            .await
            .unwrap()
            .unwrap()
            .allowed
    );
    assert!(
        handle
            .snapshot()
            .profiles
            .paused_subscription_ids
            .contains(&id)
    );
    assert_eq!(
        bus.subscription_history(id.clone())
            .await
            .unwrap()
            .revisions
            .len(),
        2
    );
    handle.shutdown().await.unwrap();

    let mut restarted = spawn();
    assert!(
        restarted
            .snapshot()
            .profiles
            .paused_subscription_ids
            .contains(&id)
    );
    restarted.bus().refresh_profile(id.clone()).await.unwrap();
    requests.await.unwrap();
    assert!(std::fs::read_to_string(&file).unwrap().contains("v3"));
    assert!(
        !restarted
            .snapshot()
            .profiles
            .paused_subscription_ids
            .contains(&id)
    );
    assert!(
        !restarted
            .bus()
            .subscription_history(id.clone())
            .await
            .unwrap()
            .paused
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn composition_rolls_back_source_refresh_and_reloads_on_history_restore() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/history", server.local_addr().unwrap());
    let requests = tokio::spawn(async move {
        for version in [1, 2, 3] {
            let (mut socket, _) = server.accept().await.unwrap();
            let _ = read_http_request(&mut socket).await;
            let name = if version == 3 { "missing" } else { "node" };
            let extra = if version == 2 {
                ", {name: new-node, type: direct}"
            } else {
                ""
            };
            let body = format!(
                "proxies: [{{name: {name}, type: http, server: localhost, port: 800{version}}}{extra}]\nrules: ['MATCH,DIRECT']"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/yaml\r\nETag: \"version{version}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let spawn = || {
        AppCoordinator::spawn(
            ConfigManager::open(dir.path()).unwrap(),
            CompilerPipeline::default(),
            KernelSupervisor::Direct(DirectProcessSupervisor::new()),
            Arc::new(NoopKernel),
            CoordinatorConfig {
                control_endpoint: ControlEndpoint::default_for_session("composition-refresh"),
                system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let mut handle = spawn();
    let bus = handle.bus();
    let entry = bus
        .import_remote_profile(url, Some("History".into()))
        .await
        .unwrap();
    let id = entry.id;
    let file = dir.path().join("profiles").join(entry.file_name);
    use verve_compiler::composition::{NodeSelection, NodeSource};
    let base =
        "proxy-groups: [{name: Work, type: select, proxies: [DIRECT]}]\nrules: ['MATCH,Work']";
    bus.import_local_profile("base", "Base", base, None)
        .await
        .unwrap();
    bus.activate_profile("base").await.unwrap();
    let node = NodeSelection {
        name: "node".into(),
        alias: Some("Imported".into()),
        groups: vec!["Work".into()],
    };
    let binding = NodeSource {
        profile_id: id.clone(),
        all_nodes: Some(NodeSelection {
            name: "All".into(),
            alias: None,
            groups: vec!["Work".into()],
        }),
        providers: vec![],
        nodes: vec![node],
    };
    bus.apply_composition(
        bus.preview_composition("base", vec![binding])
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let active = || std::fs::read_to_string(dir.path().join("runtime/active.yaml")).unwrap();
    assert!(active().contains("8001"));
    bus.refresh_profile(id.clone()).await.unwrap();
    assert!(active().contains("8002"));
    assert!(active().contains("new-node"));
    let cached = std::fs::read(&file).unwrap();
    assert!(bus.refresh_profile(id.clone()).await.is_err());
    assert_eq!(cached, std::fs::read(&file).unwrap());
    assert!(active().contains("8002"));
    let history = bus.subscription_history(id.clone()).await.unwrap();
    assert_eq!(history.revisions.len(), 1);
    bus.restore_subscription_revision(id, history.revisions[0].id)
        .await
        .unwrap();
    assert!(active().contains("8001"));
    assert!(!active().contains("new-node"));
    requests.await.unwrap();
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn scheduled_inbound_changes_pause_until_manual_refresh() {
    const OLD: &str =
        "listeners: [{name: local, type: http, port: 18001}]\nrules: [\"MATCH,DIRECT\"]\n";
    const NEW: &str =
        "listeners: [{name: local, type: http, port: 18002}]\nrules: [\"MATCH,DIRECT\"]\n";
    const NONE: &str = "rules: [\"MATCH,DIRECT\"]\n";
    const TUNNEL: &str =
        "tunnels: [\"tcp,127.0.0.1:8080,example.org:80,DIRECT\"]\nrules: [\"MATCH,DIRECT\"]\n";
    for (previous, candidate, pause) in [
        (OLD, NEW, true),
        (NONE, NEW, true),
        (NONE, TUNNEL, true),
        (NEW, NEW, false),
        (OLD, NONE, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        let mut config = manager.load_syncable().unwrap();
        let id = String::from("review");
        let file = "review.yaml";
        manager.write_profile_yaml(file, previous).unwrap();
        let path = manager.profiles_dir().join(file);
        config.profiles.push(ProfileEntry {
            id: id.clone(),
            name: id.clone(),
            file_name: file.into(),
            source: ProfileSource::Remote {
                url: "https://example.com/sub".into(),
                update_interval_mins: Some(60),
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
                accept_invalid_certs: false,
            },
            merge_file_name: None,
            script_file_name: None,
        });
        if previous == OLD {
            config.active_profile_id = Some(id.clone());
            std::fs::write(manager.active_yaml_path(), OLD).unwrap();
        }
        manager.save_syncable(&config).unwrap();
        let db = manager.open_state_store().unwrap();
        let validator = format!("{KV_META_SUB_HTTP_PREFIX}{id}");
        db.set_kv_meta(&validator, "prior", 1).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let spawn = |manager| {
            AppCoordinator::spawn(
                manager,
                CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(NoopKernel),
                CoordinatorConfig {
                    control_endpoint: ControlEndpoint::default_for_session("inbound-schedule"),
                    initial_profile_update_delay_override: Some(Duration::from_millis(30)),
                    system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
                    subscription_fetcher: Some(Arc::new(CountingFetcher {
                        calls: calls.clone(),
                        yaml: candidate,
                    })),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let mut handle = spawn(manager);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let p = handle.snapshot().profiles.clone();
                if calls.load(Ordering::SeqCst) > 0 && !p.refreshing_profile_ids.contains(&id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let profiles = handle.snapshot().profiles.clone();
        assert!(
            profiles.refresh_failures.is_empty(),
            "{:?}",
            profiles.refresh_failures
        );
        assert_eq!(profiles.paused_subscription_ids.contains(&id), pause);

        if !pause {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), candidate);
            assert!(profiles.usages.contains_key(&id));
            handle.shutdown().await.unwrap();
            continue;
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        assert_eq!(db.get_kv_meta(&validator).unwrap().unwrap().0, "prior");
        assert!(
            handle
                .bus()
                .subscription_history(id.clone())
                .await
                .unwrap()
                .revisions
                .is_empty()
        );
        if previous == OLD {
            assert!(
                handle
                    .bus()
                    .review_inbounds(id.clone())
                    .await
                    .unwrap()
                    .unwrap()
                    .allowed
            );
        }
        assert!(!profiles.usages.contains_key(&id));
        handle.shutdown().await.unwrap();
        drop(handle);
        let mut restarted = spawn(ConfigManager::open(dir.path()).unwrap());
        assert!(
            restarted
                .snapshot()
                .profiles
                .paused_subscription_ids
                .contains(&id)
        );
        restarted.bus().refresh_profile(id.clone()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), candidate);
        assert!(
            !restarted
                .snapshot()
                .profiles
                .paused_subscription_ids
                .contains(&id)
        );
        assert!(
            !restarted
                .bus()
                .review_inbounds(id.clone())
                .await
                .unwrap()
                .unwrap()
                .allowed
        );
        restarted.shutdown().await.unwrap();
    }
}
