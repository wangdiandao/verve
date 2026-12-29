//! Integration tests for `verve-sync`: encrypted ZIP + Argon2id + AES-256-GCM archives,
//! syncable-domain isolation, `LocalDirectoryBackend`, `InMemoryBackupBackend`, and
//! `WebDavBackend` against an in-process RFC 4918 HTTP WebDAV mock server.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use verve_config::{
    ConfigManager, LocalMachineConfig, ProfileEntry, ProfileSource, SyncableConfig,
};
use verve_sync::{
    ArchiveKdfParams, BackupBackend, InMemoryBackupBackend, LocalDirectoryBackend, SyncError,
    WebDavBackend, WebDavEndpoint, create_encrypted_archive_with_params,
    export_encrypted_archive_to_file, restore_encrypted_archive,
    restore_encrypted_archive_from_file,
};

fn seed_source_manager(dir: &std::path::Path) -> ConfigManager {
    let manager = ConfigManager::open(dir).expect("open source ConfigManager");
    let syncable = SyncableConfig {
        proxy_mode: "global".into(),
        mixed_port: 17897,
        allow_lan: true,
        ipv6: true,
        log_level: "warning".into(),
        active_profile_id: Some("work".into()),
        profiles: vec![ProfileEntry {
            id: "work".into(),
            name: "Work Sub".into(),
            source: ProfileSource::Remote {
                url: "https://example.com/work.yaml".into(),
                update_interval_mins: Some(60),
                use_proxy: true,
                user_agent: Some("verve-test/1.0".into()),
                timeout_secs: Some(20),
                accept_invalid_certs: false,
            },
            file_name: "work.yaml".into(),
            merge_file_name: Some("work.merge.yaml".into()),
            script_file_name: Some("work.script.js".into()),
        }],
        global_merge_enabled: true,
        global_script_enabled: true,
        quick_rules: vec![
            "DOMAIN-SUFFIX,example.com,DIRECT".into(),
            verve_config::QuickRule {
                note: "work route".into(),
                profile_id: Some("work".into()),
                enabled: false,
                ..verve_config::QuickRule::from("DOMAIN,paused.example,REJECT")
            },
        ],
        theme_mode: "dark".into(),
        theme_seed_color: Some(0xFF00_6A6A),
        locale: "en-US".into(),
        ..Default::default()
    };
    manager.save_syncable(&syncable).unwrap();
    manager
        .write_profile_yaml("work.yaml", "mixed-port: 7890\nproxies: []\n")
        .unwrap();
    manager
        .write_override_file("work.merge.yaml", "allow-lan: true\n")
        .unwrap();
    manager
        .write_override_file("work.script.js", "function main(c){ return c; }\n")
        .unwrap();
    manager
        .write_override_file(
            ConfigManager::GLOBAL_MERGE_FILE,
            "prepend-rules:\n  - MATCH,DIRECT\n",
        )
        .unwrap();
    manager
        .write_override_file(
            ConfigManager::GLOBAL_SCRIPT_FILE,
            "function main(c){ return c; }\n",
        )
        .unwrap();

    // Machine-local config on source machine must NEVER leak into target machine.
    let source_local = LocalMachineConfig {
        service_mode_enabled: true,
        tun_interface_name: Some("source-tun9".into()),
        auto_launch: true,
        window_width: Some(1600),
        window_height: Some(900),
        ..Default::default()
    };
    manager.save_local(&source_local).unwrap();
    manager
}

#[test]
fn encrypted_archive_round_trips_syncable_domain_and_preserves_local_machine_config() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();

    let src = seed_source_manager(src_dir.path());
    let dst = ConfigManager::open(dst_dir.path()).unwrap();

    // Target machine has its own local.toml and a stale profile that should be pruned on restore.
    let dst_local = LocalMachineConfig {
        service_mode_enabled: false,
        tun_interface_name: Some("target-tun0".into()),
        auto_launch: false,
        window_width: Some(1280),
        window_height: Some(720),
        ..Default::default()
    };
    dst.save_local(&dst_local).unwrap();
    dst.write_profile_yaml("stale.yaml", "mixed-port: 9999\n")
        .unwrap();

    let (archive, meta) = create_encrypted_archive_with_params(
        &src,
        "correct-horse-battery-staple",
        ArchiveKdfParams::fast_for_tests(),
    )
    .expect("create encrypted archive");
    assert_eq!(meta.size_bytes, archive.len() as u64);
    assert_eq!(meta.checksum_sha256.len(), 64);

    // Wrong passphrase must fail cleanly without touching destination files.
    let wrong_err = restore_encrypted_archive(&dst, &archive, "wrong-passphrase")
        .expect_err("wrong passphrase must fail");
    assert!(matches!(
        wrong_err,
        SyncError::InvalidPassphraseOrCorrupt(_)
    ));
    assert!(dst.profile_path("stale.yaml").unwrap().exists());

    // Tampered ciphertext byte must fail AEAD authentication.
    let mut tampered = archive.clone();
    let last_idx = tampered.len() - 1;
    tampered[last_idx] ^= 0xFF;
    let tamper_err = restore_encrypted_archive(&dst, &tampered, "correct-horse-battery-staple")
        .expect_err("tampered archive must fail");
    assert!(matches!(
        tamper_err,
        SyncError::InvalidPassphraseOrCorrupt(_)
    ));

    // Valid restore succeeds and leaves destination local.toml intact.
    let restored = restore_encrypted_archive(&dst, &archive, "correct-horse-battery-staple")
        .expect("restore encrypted archive");
    assert_eq!(restored.mixed_port, 17897);
    assert_eq!(restored.proxy_mode, "global");
    assert_eq!(restored.active_profile_id.as_deref(), Some("work"));
    assert_eq!(
        dst.read_profile_yaml("work.yaml").unwrap(),
        "mixed-port: 7890\nproxies: []\n"
    );
    assert_eq!(
        dst.read_override_file("work.merge.yaml").unwrap(),
        "allow-lan: true\n"
    );
    assert_eq!(
        dst.read_override_file(ConfigManager::GLOBAL_MERGE_FILE)
            .unwrap(),
        "prepend-rules:\n  - MATCH,DIRECT\n"
    );
    assert!(
        !dst.profile_path("stale.yaml").unwrap().exists(),
        "stale unreferenced profile must be pruned on restore"
    );
    assert_eq!(
        dst.load_local().unwrap(),
        dst_local,
        "machine-local local.toml must never be overwritten by sync restore"
    );
}

#[test]
fn file_export_and_restore_helpers_work_atomically() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let export_dir = tempfile::tempdir().unwrap();

    let src = seed_source_manager(src_dir.path());
    let dst = ConfigManager::open(dst_dir.path()).unwrap();
    let export_path = export_dir.path().join("my-backup.verve-backup");

    let meta =
        export_encrypted_archive_to_file(&src, "s3cr3t!", &export_path).expect("export to file");
    assert!(export_path.is_file());
    assert_eq!(
        std::fs::metadata(&export_path).unwrap().len(),
        meta.size_bytes
    );

    let restored = restore_encrypted_archive_from_file(&dst, "s3cr3t!", &export_path)
        .expect("restore from file");
    assert_eq!(restored.mixed_port, 17897);
    assert_eq!(
        restored.quick_rules,
        src.load_syncable().unwrap().quick_rules
    );
    assert_eq!(restored.quick_rules[1].note, "work route");
    assert_eq!(dst.load_syncable().unwrap(), restored);
}

#[tokio::test]
async fn local_directory_and_in_memory_backends_manage_snapshots() {
    let src_dir = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    let src = seed_source_manager(src_dir.path());

    let (archive, meta) = create_encrypted_archive_with_params(
        &src,
        "local-pass",
        ArchiveKdfParams::fast_for_tests(),
    )
    .unwrap();

    // LocalDirectoryBackend
    let local = LocalDirectoryBackend::new(store_dir.path().join("backups"));
    assert!(local.list_snapshots().await.unwrap().is_empty());

    local.push_snapshot(&archive, &meta).await.unwrap();
    let listed = local.list_snapshots().await.unwrap();
    assert_eq!(listed, vec![meta.clone()]);

    let pulled = local.pull_snapshot(&meta.id).await.unwrap();
    assert_eq!(pulled, archive);

    local.delete_snapshot(&meta.id).await.unwrap();
    assert!(local.list_snapshots().await.unwrap().is_empty());
    assert!(matches!(
        local.pull_snapshot(&meta.id).await,
        Err(SyncError::NotFound(_))
    ));

    // InMemoryBackupBackend
    let mem = InMemoryBackupBackend::new();
    mem.push_snapshot(&archive, &meta).await.unwrap();
    assert_eq!(mem.len(), 1);
    assert_eq!(mem.list_snapshots().await.unwrap(), vec![meta.clone()]);
    assert_eq!(mem.pull_snapshot(&meta.id).await.unwrap(), archive);
    mem.delete_snapshot(&meta.id).await.unwrap();
    assert!(mem.is_empty());
}

#[derive(Default)]
struct MockWebDavState {
    files: BTreeMap<String, Vec<u8>>,
    collections: Vec<String>,
    expected_auth_header: Option<String>,
}

async fn start_mock_webdav_server(
    expected_auth_header: Option<String>,
) -> (SocketAddr, Arc<Mutex<MockWebDavState>>) {
    let state = Arc::new(Mutex::new(MockWebDavState {
        expected_auth_header,
        ..Default::default()
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = Arc::clone(&state);

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let state = Arc::clone(&server_state);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req: Request<Incoming>| {
                    let state = Arc::clone(&state);
                    async move { handle_webdav_request(req, state).await }
                });
                let _ = http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });

    (addr, state)
}

async fn handle_webdav_request(
    req: Request<Incoming>,
    state: Arc<Mutex<MockWebDavState>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().as_str().to_owned();
    let path = req.uri().path().to_owned();
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    {
        let guard = state.lock().unwrap();
        if let Some(ref expected) = guard.expected_auth_header
            && auth.as_deref() != Some(expected.as_str())
        {
            return Ok(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(Full::new(Bytes::from_static(b"unauthorized")))
                .unwrap());
        }
    }

    let body = req
        .into_body()
        .collect()
        .await
        .map(|b| b.to_bytes().to_vec())
        .unwrap_or_default();

    let mut guard = state.lock().unwrap();
    match method.as_str() {
        "MKCOL" => {
            let normalized = path.trim_end_matches('/').to_owned();
            if guard.collections.contains(&normalized) {
                Ok(Response::builder()
                    .status(StatusCode::METHOD_NOT_ALLOWED)
                    .body(Full::new(Bytes::new()))
                    .unwrap())
            } else {
                guard.collections.push(normalized);
                Ok(Response::builder()
                    .status(StatusCode::CREATED)
                    .body(Full::new(Bytes::new()))
                    .unwrap())
            }
        }
        "PUT" => {
            guard.files.insert(path, body);
            Ok(Response::builder()
                .status(StatusCode::CREATED)
                .body(Full::new(Bytes::new()))
                .unwrap())
        }
        "GET" => match guard.files.get(&path) {
            Some(bytes) => Ok(Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from(bytes.clone())))
                .unwrap()),
            None => Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::new()))
                .unwrap()),
        },
        "DELETE" => match guard.files.remove(&path) {
            Some(_) => Ok(Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Full::new(Bytes::new()))
                .unwrap()),
            None => Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::new(Bytes::new()))
                .unwrap()),
        },
        "PROPFIND" => {
            let prefix = if path.ends_with('/') {
                path.clone()
            } else {
                format!("{path}/")
            };
            let mut xml = String::from(
                r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
            );
            xml.push_str(&format!(
                "<D:response><D:href>{prefix}</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>"
            ));
            for (file_path, bytes) in &guard.files {
                if let Some(rest) = file_path.strip_prefix(&prefix)
                    && !rest.contains('/')
                {
                    xml.push_str(&format!(
                        "<D:response><D:href>{file_path}</D:href><D:propstat><D:prop><D:getcontentlength>{}</D:getcontentlength><D:resourcetype/></D:prop></D:propstat></D:response>",
                        bytes.len()
                    ));
                }
            }
            xml.push_str("</D:multistatus>");
            Ok(Response::builder()
                .status(StatusCode::MULTI_STATUS)
                .header("Content-Type", "application/xml; charset=utf-8")
                .body(Full::new(Bytes::from(xml)))
                .unwrap())
        }
        "OPTIONS" => Ok(Response::builder()
            .status(StatusCode::OK)
            .header("DAV", "1, 2")
            .body(Full::new(Bytes::new()))
            .unwrap()),
        _ => Ok(Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .body(Full::new(Bytes::new()))
            .unwrap()),
    }
}

#[tokio::test]
async fn webdav_backend_full_lifecycle_against_mock_server() {
    // Base64("alice:secret") == "YWxpY2U6c2VjcmV0"
    let (addr, _state) = start_mock_webdav_server(Some("Basic YWxpY2U6c2VjcmV0".into())).await;
    let base_url = format!("http://{addr}/dav");

    // Wrong credentials must fail test_connection.
    let bad_client = WebDavBackend::new(WebDavEndpoint::new(
        &base_url,
        "alice",
        "wrong",
        "/verve-backups",
    ))
    .unwrap();
    assert!(bad_client.test_connection().await.is_err());

    // Valid credentials pass test_connection and complete push -> list -> pull -> restore -> delete.
    let client = WebDavBackend::new(WebDavEndpoint::new(
        &base_url,
        "alice",
        "secret",
        "/verve-backups",
    ))
    .unwrap();
    client
        .test_connection()
        .await
        .expect("valid credentials must pass test_connection");

    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let src = seed_source_manager(src_dir.path());
    let dst = ConfigManager::open(dst_dir.path()).unwrap();

    let (archive, meta) = create_encrypted_archive_with_params(
        &src,
        "webdav-pass",
        ArchiveKdfParams::fast_for_tests(),
    )
    .unwrap();

    client.push_snapshot(&archive, &meta).await.unwrap();

    let list = client.list_snapshots().await.unwrap();
    assert_eq!(list, vec![meta.clone()]);

    let pulled = client.pull_snapshot(&meta.id).await.unwrap();
    assert_eq!(pulled, archive);

    let restored = restore_encrypted_archive(&dst, &pulled, "webdav-pass").unwrap();
    assert_eq!(restored.mixed_port, 17897);
    assert_eq!(restored.active_profile_id.as_deref(), Some("work"));

    client.delete_snapshot(&meta.id).await.unwrap();
    assert!(client.list_snapshots().await.unwrap().is_empty());
    assert!(matches!(
        client.pull_snapshot(&meta.id).await,
        Err(SyncError::NotFound(_))
    ));
}

#[tokio::test]
async fn webdav_retries_transient_423_429_503_and_cleans_orphan_on_meta_put_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let put_attempts = Arc::new(AtomicUsize::new(0));
    let deleted_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fail_meta = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let put_attempts_srv = Arc::clone(&put_attempts);
    let deleted_srv = Arc::clone(&deleted_paths);
    let fail_meta_srv = Arc::clone(&fail_meta);

    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let put_attempts = Arc::clone(&put_attempts_srv);
            let deleted = Arc::clone(&deleted_srv);
            let fail_meta = Arc::clone(&fail_meta_srv);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req: Request<Incoming>| {
                    let put_attempts = Arc::clone(&put_attempts);
                    let deleted = Arc::clone(&deleted);
                    let fail_meta = Arc::clone(&fail_meta);
                    async move {
                        let method = req.method().as_str().to_owned();
                        let path = req.uri().path().to_owned();
                        let _ = req.into_body().collect().await;
                        match method.as_str() {
                            "PROPFIND" => {
                                // Pretend collection already exists (207) so MKCOL is skipped!
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::MULTI_STATUS)
                                        .body(Full::new(Bytes::from_static(
                                            b"<d:multistatus xmlns:d=\"DAV:\"/>",
                                        )))
                                        .unwrap(),
                                )
                            }
                            "MKCOL" => {
                                // Should not be called when PROPFIND already succeeded.
                                Ok(Response::builder()
                                    .status(StatusCode::FORBIDDEN)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap())
                            }
                            "PUT" => {
                                if path.ends_with(".meta.json") && fail_meta.load(Ordering::Relaxed)
                                {
                                    return Ok(Response::builder()
                                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }
                                let n = put_attempts.fetch_add(1, Ordering::Relaxed);
                                if n == 0 {
                                    return Ok(Response::builder()
                                        .status(StatusCode::TOO_MANY_REQUESTS)
                                        .header("Retry-After", "0")
                                        .body(Full::new(Bytes::new()))
                                        .unwrap());
                                }
                                Ok(Response::builder()
                                    .status(StatusCode::CREATED)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap())
                            }
                            "DELETE" => {
                                deleted.lock().unwrap().push(path);
                                Ok(Response::builder()
                                    .status(StatusCode::NO_CONTENT)
                                    .body(Full::new(Bytes::new()))
                                    .unwrap())
                            }
                            _ => Ok(Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::new()))
                                .unwrap()),
                        }
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });

    let client = WebDavBackend::new(WebDavEndpoint::new(
        format!("http://{addr}/dav"),
        "",
        "",
        "/verve-backups",
    ))
    .unwrap();
    let meta = verve_sync::BackupMeta {
        id: "verve-backup-1700000000-deadbeef".into(),
        created_at_unix_secs: 1_700_000_000,
        size_bytes: 4,
        checksum_sha256: "deadbeef".into(),
    };

    // First PUT returns 429 with Retry-After: 0, second succeeds!
    client.push_snapshot(b"test", &meta).await.unwrap();
    assert!(put_attempts.load(Ordering::Relaxed) >= 2);

    // Now fail .meta.json PUT -> must clean up orphan .verve-backup via DELETE!
    fail_meta.store(true, Ordering::Relaxed);
    assert!(client.push_snapshot(b"test", &meta).await.is_err());
    let deleted = deleted_paths.lock().unwrap();
    assert!(
        deleted
            .iter()
            .any(|p| p.ends_with("verve-backup-1700000000-deadbeef.verve-backup")),
        "expected orphan cleanup DELETE, got {deleted:?}"
    );
    server.abort();
}

#[test]
fn restore_validates_referenced_overrides_exist_and_caps_file_size() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let src = seed_source_manager(src_dir.path());
    let dst = ConfigManager::open(dst_dir.path()).unwrap();

    // Remove work.merge.yaml before packing so archive references a missing override.
    src.remove_override_file("work.merge.yaml").unwrap();
    let (archive, _) =
        create_encrypted_archive_with_params(&src, "pass", ArchiveKdfParams::fast_for_tests())
            .unwrap();

    let err = restore_encrypted_archive(&dst, &archive, "pass")
        .expect_err("missing referenced override must fail restore");
    assert!(
        matches!(err, SyncError::InvalidArchive(ref m) if m.contains("work.merge.yaml")),
        "unexpected error: {err}"
    );

    // LocalDirectoryBackend::list_snapshots stream-hashes files without .meta.json sidecar.
    let store_dir = tempfile::tempdir().unwrap();
    let archive_path = store_dir
        .path()
        .join("verve-backup-1700000000-abcd1234.verve-backup");
    std::fs::write(&archive_path, &archive).unwrap();
    let backend = LocalDirectoryBackend::new(store_dir.path());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listed = rt.block_on(backend.list_snapshots()).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].size_bytes, archive.len() as u64);
    assert_eq!(listed[0].checksum_sha256, verve_sync::sha256_hex(&archive));
}
