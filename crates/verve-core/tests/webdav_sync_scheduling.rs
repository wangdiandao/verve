//! Headless integration tests for B9: WebDAV scheduled auto-sync `kv_meta` persistence,
//! local syncable fingerprint deduplication, failure exponential backoff, `-auto` snapshot
//! retention (`KEEP_AUTO_SNAPSHOTS = 10`), and `RuntimeSlice::webdav_sync_status` projection.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use verve_core::compiler::CompilerPipeline;
use verve_core::config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigManager, KV_META_WEBDAV_FINGERPRINT, KV_META_WEBDAV_LAST_SYNC, WebDavConfig,
};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sync::{
    ARCHIVE_FORMAT_VERSION, ArchiveKdfParams, BackupBackend, BackupMeta, InMemoryBackupBackend,
    KEEP_AUTO_SNAPSHOTS, SyncError, is_auto_snapshot_id,
};
use verve_core::sys::{InMemoryAutoLaunchBackend, InMemorySystemProxyBackend};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoordinatorHandle, WebDavSyncOutcome, WebDavSyncStatus,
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

struct ProgrammableBackupBackend {
    inner: InMemoryBackupBackend,
    fail_push: AtomicBool,
    push_attempts: AtomicUsize,
}

impl ProgrammableBackupBackend {
    fn new(fail_push: bool) -> Self {
        Self {
            inner: InMemoryBackupBackend::default(),
            fail_push: AtomicBool::new(fail_push),
            push_attempts: AtomicUsize::new(0),
        }
    }

    fn set_fail_push(&self, fail: bool) {
        self.fail_push.store(fail, Ordering::SeqCst);
    }

    fn push_attempts(&self) -> usize {
        self.push_attempts.load(Ordering::SeqCst)
    }
}

impl BackupBackend for ProgrammableBackupBackend {
    async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
        self.inner.list_snapshots().await
    }

    async fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> Result<(), SyncError> {
        self.push_attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail_push.load(Ordering::SeqCst) {
            return Err(SyncError::InsufficientStorage(
                "WebDAV PUT `https://user:secret@dav.example.com/dav/snap` failed: server storage quota exceeded (HTTP 507)".into(),
            ));
        }
        self.inner.push_snapshot(archive, meta).await
    }

    async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
        self.inner.pull_snapshot(id).await
    }

    async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
        self.inner.delete_snapshot(id).await
    }
}

fn test_webdav_config(interval_mins: u32) -> WebDavConfig {
    WebDavConfig {
        enabled: true,
        url: "https://dav.example.com/dav".into(),
        username: "alice".into(),
        password: "dav-password".into(),
        remote_dir: "/verve-backups".into(),
        backup_passphrase: "backup-passphrase".into(),
        auto_sync_interval_mins: Some(interval_mins),
        use_proxy: false,
    }
}

fn spawn_test_coordinator(
    dir: &Path,
    backend: Arc<ProgrammableBackupBackend>,
    clock: Arc<AtomicI64>,
) -> CoordinatorHandle<NoopKernel> {
    let cfg_mgr = ConfigManager::open(dir).expect("open config manager");
    AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("webdav-sched-test"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
            backup_backend: Some(backend),
            webdav_clock: Some(Arc::new(move || clock.load(Ordering::SeqCst))),
            auto_update_tick_interval_override: Some(Duration::from_millis(20)),
            webdav_kdf_params_override: Some(ArchiveKdfParams::fast_for_tests()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator")
}

async fn wait_for_sync_status(
    handle: &CoordinatorHandle<NoopKernel>,
    label: &str,
    mut pred: impl FnMut(Option<&WebDavSyncStatus>) -> bool,
) -> WebDavSyncStatus {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = handle.snapshot();
        if !snap.runtime.webdav_backing_up && pred(snap.runtime.webdav_sync_status.as_ref()) {
            return snap
                .runtime
                .webdav_sync_status
                .clone()
                .expect("status present when predicate matched");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for WebDAV sync status: {label}; current={:?}",
            snap.runtime.webdav_sync_status
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn webdav_startup_respects_kv_meta_and_skips_unchanged_auto_sync() {
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);
    assert_eq!(ARCHIVE_FORMAT_VERSION, 1);

    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(ProgrammableBackupBackend::new(false));
    let clock = Arc::new(AtomicI64::new(1_760_000_000));

    let mut handle = spawn_test_coordinator(dir.path(), Arc::clone(&backend), Arc::clone(&clock));
    handle
        .bus()
        .update_webdav_settings(test_webdav_config(60))
        .await
        .expect("save webdav config");

    // 1. First scheduled auto-sync uploads a `-auto` snapshot and persists `kv_meta`.
    let status = wait_for_sync_status(&handle, "initial auto upload", |s| {
        s.is_some_and(|st| st.outcome == WebDavSyncOutcome::Uploaded)
    })
    .await;
    assert_eq!(status.at_unix_secs, 1_760_000_000);
    assert_eq!(status.last_success_unix_secs, Some(1_760_000_000));
    assert_eq!(status.consecutive_failures, 0);
    assert_eq!(backend.push_attempts(), 1);

    let snaps = backend.list_snapshots().await.unwrap();
    assert_eq!(snaps.len(), 1);
    assert!(is_auto_snapshot_id(&snaps[0].id));
    assert!(
        !dir.path().join("runtime").join("webdav-sync.json").exists(),
        "B9 must store WebDAV sync state in state.db kv_meta, not runtime/webdav-sync.json"
    );

    handle.shutdown().await.unwrap();

    // Verify `kv_meta` holds both `webdav:last_sync` and `webdav:fingerprint`, and the local
    // fingerprint is never written to remote BackupMeta.
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let store = cfg_mgr.open_state_store().unwrap();
    let (fp_before, _) = store
        .get_kv_meta(KV_META_WEBDAV_FINGERPRINT)
        .unwrap()
        .expect("webdav:fingerprint persisted");
    assert_eq!(fp_before.len(), 64);
    assert_ne!(snaps[0].checksum_sha256, fp_before);
    assert!(
        store
            .get_kv_meta(KV_META_WEBDAV_LAST_SYNC)
            .unwrap()
            .is_some()
    );
    drop(store);

    // 2. Restart coordinator 10 minutes later: must hydrate status from `kv_meta` and NOT upload.
    clock.store(1_760_000_600, Ordering::SeqCst);
    let mut handle = spawn_test_coordinator(dir.path(), Arc::clone(&backend), Arc::clone(&clock));
    let boot_status = handle
        .snapshot()
        .runtime
        .webdav_sync_status
        .clone()
        .expect("hydrated from kv_meta on startup");
    assert_eq!(boot_status.outcome, WebDavSyncOutcome::Uploaded);
    assert_eq!(boot_status.last_success_unix_secs, Some(1_760_000_000));

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        backend.push_attempts(),
        1,
        "restarting before interval must not trigger a duplicate upload"
    );

    // 3. Advance clock past the 60-minute interval with unchanged syncable config:
    //    auto-sync must skip uploading and only refresh the check timestamp.
    clock.store(1_760_003_700, Ordering::SeqCst);
    let skipped = wait_for_sync_status(&handle, "unchanged skip", |s| {
        s.is_some_and(|st| {
            st.outcome == WebDavSyncOutcome::SkippedUnchanged && st.at_unix_secs == 1_760_003_700
        })
    })
    .await;
    assert_eq!(skipped.last_success_unix_secs, Some(1_760_000_000));
    assert_eq!(skipped.consecutive_failures, 0);
    assert_eq!(
        backend.push_attempts(),
        1,
        "unchanged syncable fingerprint must skip WebDAV upload"
    );

    // 4. Modify syncable config and advance clock past next interval -> uploads a new snapshot!
    handle
        .bus()
        .set_theme_seed_color(Some(0xFF3A_7D62))
        .await
        .expect("change syncable theme seed");
    clock.store(1_760_007_400, Ordering::SeqCst);
    let uploaded2 = wait_for_sync_status(&handle, "upload after config change", |s| {
        s.is_some_and(|st| {
            st.outcome == WebDavSyncOutcome::Uploaded && st.at_unix_secs == 1_760_007_400
        })
    })
    .await;
    assert_eq!(uploaded2.last_success_unix_secs, Some(1_760_007_400));
    assert_eq!(backend.push_attempts(), 2);

    handle.shutdown().await.unwrap();

    let store = cfg_mgr.open_state_store().unwrap();
    let (fp_after, _) = store
        .get_kv_meta(KV_META_WEBDAV_FINGERPRINT)
        .unwrap()
        .expect("updated fingerprint persisted");
    assert_ne!(fp_before, fp_after);
}

#[tokio::test]
async fn webdav_auto_sync_failure_exponential_backoff_and_recovery() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(ProgrammableBackupBackend::new(true));
    let clock = Arc::new(AtomicI64::new(1_760_010_000));

    let mut handle = spawn_test_coordinator(dir.path(), Arc::clone(&backend), Arc::clone(&clock));
    handle
        .bus()
        .update_webdav_settings(test_webdav_config(60))
        .await
        .expect("save webdav config");

    // Failure #1 at T0 -> 5 minute (300s) backoff.
    let fail1 = wait_for_sync_status(&handle, "first failure", |s| {
        s.is_some_and(|st| st.outcome == WebDavSyncOutcome::Failed && st.consecutive_failures == 1)
    })
    .await;
    assert_eq!(fail1.next_retry_at_unix_secs, Some(1_760_010_300));
    let err_msg = fail1.error_redacted.as_deref().unwrap_or_default();
    assert!(
        err_msg.contains("507"),
        "expected 507 detail, got: {err_msg}"
    );
    assert!(
        !err_msg.contains("secret"),
        "credentials must be redacted in persisted status: {err_msg}"
    );
    assert_eq!(backend.push_attempts(), 1);

    // 1 second before backoff deadline: must NOT retry yet.
    clock.store(1_760_010_299, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(backend.push_attempts(), 1);

    // Failure #2 at T0 + 300 -> 10 minute (600s) backoff.
    clock.store(1_760_010_300, Ordering::SeqCst);
    let fail2 = wait_for_sync_status(&handle, "second failure", |s| {
        s.is_some_and(|st| st.outcome == WebDavSyncOutcome::Failed && st.consecutive_failures == 2)
    })
    .await;
    assert_eq!(fail2.next_retry_at_unix_secs, Some(1_760_010_900));
    assert_eq!(backend.push_attempts(), 2);

    // Failure #3 at T0 + 900 -> 20 minute (1200s) backoff.
    clock.store(1_760_010_900, Ordering::SeqCst);
    let fail3 = wait_for_sync_status(&handle, "third failure", |s| {
        s.is_some_and(|st| st.outcome == WebDavSyncOutcome::Failed && st.consecutive_failures == 3)
    })
    .await;
    assert_eq!(fail3.next_retry_at_unix_secs, Some(1_760_012_100));
    assert_eq!(backend.push_attempts(), 3);

    // Server recovers -> retry at T0 + 2100 succeeds and resets failure backoff.
    backend.set_fail_push(false);
    clock.store(1_760_012_100, Ordering::SeqCst);
    let recovered = wait_for_sync_status(&handle, "recovery upload", |s| {
        s.is_some_and(|st| {
            st.outcome == WebDavSyncOutcome::Uploaded && st.consecutive_failures == 0
        })
    })
    .await;
    assert_eq!(recovered.next_retry_at_unix_secs, None);
    assert_eq!(recovered.error_redacted, None);
    assert_eq!(recovered.last_success_unix_secs, Some(1_760_012_100));
    assert_eq!(backend.push_attempts(), 4);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn webdav_auto_sync_retention_keeps_10_auto_and_preserves_all_manual_snapshots() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(ProgrammableBackupBackend::new(false));
    let clock = Arc::new(AtomicI64::new(1_760_100_000));

    let mut handle = spawn_test_coordinator(dir.path(), Arc::clone(&backend), Arc::clone(&clock));

    // Configure WebDAV initially disabled so manual snapshots happen cleanly first.
    let mut cfg = test_webdav_config(60);
    cfg.enabled = false;
    handle
        .bus()
        .update_webdav_settings(cfg.clone())
        .await
        .expect("save webdav config");

    let mut manual_ids = Vec::new();
    for idx in 0..3_i64 {
        clock.store(1_760_100_000 + idx * 10, Ordering::SeqCst);
        let meta = handle
            .bus()
            .webdav_backup_now(None)
            .await
            .expect("manual backup succeeds");
        assert!(
            !is_auto_snapshot_id(&meta.id),
            "manual backup must not have -auto suffix: {}",
            meta.id
        );
        manual_ids.push(meta.id);
    }

    // Enable scheduled auto-sync and perform 12 distinct auto-sync uploads.
    cfg.enabled = true;
    handle
        .bus()
        .update_webdav_settings(cfg)
        .await
        .expect("enable auto sync");

    let mut base_ts = 1_760_200_000_i64;
    for i in 0..12_u32 {
        handle
            .bus()
            .set_theme_seed_color(Some(0xFF10_0000 + i))
            .await
            .expect("mutate syncable config");
        base_ts += 3700;
        clock.store(base_ts, Ordering::SeqCst);
        let st = wait_for_sync_status(&handle, &format!("auto upload #{i}"), |s| {
            s.is_some_and(|st| {
                st.outcome == WebDavSyncOutcome::Uploaded && st.at_unix_secs == base_ts
            })
        })
        .await;
        assert_eq!(st.at_unix_secs, base_ts);
    }

    let snaps = backend.list_snapshots().await.unwrap();
    let auto_snaps: Vec<&BackupMeta> = snaps
        .iter()
        .filter(|m| is_auto_snapshot_id(&m.id))
        .collect();
    let manual_snaps: Vec<&BackupMeta> = snaps
        .iter()
        .filter(|m| !is_auto_snapshot_id(&m.id))
        .collect();

    assert_eq!(
        auto_snaps.len(),
        KEEP_AUTO_SNAPSHOTS,
        "must retain exactly {KEEP_AUTO_SNAPSHOTS} newest -auto snapshots"
    );
    assert_eq!(
        manual_snaps.len(),
        3,
        "manual snapshots must never be pruned by auto retention"
    );
    for expected_manual in &manual_ids {
        assert!(
            manual_snaps.iter().any(|m| &m.id == expected_manual),
            "manual snapshot `{expected_manual}` must remain intact"
        );
    }
    // The 2 oldest auto timestamps (`1_760_203_700` and `1_760_207_400`) must have been pruned.
    let min_retained_auto_ts = auto_snaps
        .iter()
        .map(|m| m.created_at_unix_secs)
        .min()
        .unwrap();
    assert_eq!(min_retained_auto_ts, 1_760_200_000 + 3 * 3700);

    handle.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn local_schedule_verifies_credentials_restarts_and_retries_without_webdav() {
    use verve_core::{LocalBackupAction as Action, LocalBackupFailure};
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicI64::new(1000));
    let spawn = || {
        spawn_test_coordinator(
            dir.path(),
            Arc::new(ProgrammableBackupBackend::new(false)),
            clock.clone(),
        )
    };
    let mut handle = spawn();
    let bus = handle.bus();
    assert!(bus.local_backup(Action::Run).await.is_err());
    assert!(
        bus.local_backup(Action::Enable {
            minutes: 0,
            passphrase: None
        })
        .await
        .is_err()
    );
    assert!(
        bus.local_backup(Action::Enable {
            minutes: 10,
            passphrase: None
        })
        .await
        .is_err()
    );
    let secret = "dpapi:private-test-value";
    let enable = Action::Enable {
        minutes: 10,
        passphrase: Some(secret.into()),
    };
    assert!(!format!("{enable:?}").contains(secret));
    let first = bus.local_backup(enable).await.unwrap();
    assert_eq!(first.next_check, Some(1600));
    assert!(first.path.as_ref().unwrap().is_file());
    assert!(
        bus.local_backup(Action::Enable {
            minutes: 1,
            passphrase: Some("wrong".into())
        })
        .await
        .is_err()
    );
    assert_eq!(
        bus.local_backup(Action::Status).await.unwrap().minutes,
        Some(10)
    );
    handle.shutdown().await.unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let (store, _) = manager.open_state_store_or_recover().unwrap();
    let saved = || {
        store
            .get_kv_meta("device:local_backup_v1")
            .unwrap()
            .unwrap()
            .0
    };
    assert!(!saved().contains(secret));
    assert!(saved().contains("dpapi:"));
    let mut handle = spawn();
    let bus = handle.bus();
    let reused = bus.local_backup(Action::Run).await.unwrap();
    assert_eq!(first.path, reused.path);
    let index = manager.backups_dir().join("automatic/index-v1.json");
    let original = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"damaged").unwrap();
    clock.store(1600, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = bus.local_backup(Action::Status).await.unwrap();
            if status.failure == Some(LocalBackupFailure::Archive) {
                assert_eq!(status.next_check, Some(1660));
                assert_eq!(first.path, status.path);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(index, original).unwrap();
    clock.store(1660, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = bus.local_backup(Action::Status).await.unwrap();
            if status.next_check == Some(2260) {
                assert!(status.failure.is_none());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let disabled = bus.local_backup(Action::Disable).await.unwrap();
    assert_eq!(disabled.minutes, None);
    assert!(!saved().contains("dpapi:"));
    assert!(first.path.unwrap().exists());
    assert!(bus.local_backup(Action::Run).await.is_err());
    handle.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn local_edits_share_one_early_deadline_across_restart() {
    use verve_core::LocalBackupAction as Action;
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicI64::new(1000));
    let spawn = || {
        spawn_test_coordinator(
            dir.path(),
            Arc::new(ProgrammableBackupBackend::new(false)),
            clock.clone(),
        )
    };
    let mut handle = spawn();
    let bus = handle.bus();
    let initial = bus
        .local_backup(Action::Enable {
            minutes: 60,
            passphrase: Some("local-edits-test".into()),
        })
        .await
        .unwrap();
    bus.set_theme_mode("light").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while bus.local_backup(Action::Status).await.unwrap().next_check != Some(1030) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    clock.store(1010, Ordering::SeqCst);
    bus.set_theme_mode("dark").await.unwrap();
    handle.shutdown().await.unwrap();
    let mut handle = spawn();
    let bus = handle.bus();
    let pending = bus.local_backup(Action::Status).await.unwrap();
    assert_eq!(pending.path, initial.path);
    assert_eq!(pending.next_check, Some(1030));
    clock.store(1030, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let status = bus.local_backup(Action::Status).await.unwrap();
            if status.next_check == Some(4630) {
                assert_ne!(initial.path, status.path);
                assert!(status.path.unwrap().is_file());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    handle.shutdown().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn protected_edits_restore_prior_content_and_reject_invalid_checkpoints() {
    use verve_core::{LocalBackupAction as Action, OverrideTarget};
    let dir = tempfile::tempdir().unwrap();
    let mut handle = spawn_test_coordinator(
        dir.path(),
        Arc::new(ProgrammableBackupBackend::new(false)),
        Arc::new(AtomicI64::new(1000)),
    );
    let bus = handle.bus();
    let secret = "checkpoint-test";
    bus.local_backup(Action::Enable {
        minutes: 60,
        passphrase: Some(secret.into()),
    })
    .await
    .unwrap();
    let initial = "proxies: [{name: Original, type: direct}]\nrules: ['MATCH,DIRECT']";
    let entry = bus
        .import_local_profile("example", "Example", initial, None)
        .await
        .unwrap();
    let target = || OverrideTarget::ProfileRaw(entry.id.clone());
    let revised = initial.replace("Original", "Edited");
    bus.save_override_content(target(), revised.clone())
        .await
        .unwrap();
    let prior = bus
        .local_backup(Action::Status)
        .await
        .unwrap()
        .path
        .unwrap();
    let other = tempfile::tempdir().unwrap();
    let restored = ConfigManager::open(other.path()).unwrap();
    verve_core::sync::restore_encrypted_archive_from_file(&restored, secret, &prior).unwrap();
    assert_eq!(
        restored.read_profile_yaml(&entry.file_name).unwrap(),
        initial
    );
    let index = prior.parent().unwrap().join("index-v1.json");
    let original_index = std::fs::read(&index).unwrap();
    std::fs::write(&index, b"broken").unwrap();
    assert!(bus.delete_profile(entry.id.clone()).await.is_err());
    assert!(bus.save_override_content(target(), initial).await.is_err());
    assert_eq!(bus.read_override_content(target()).await.unwrap(), revised);
    std::fs::write(&index, original_index).unwrap();

    let (reply, cancelled) = tokio::sync::oneshot::channel();
    bus.dispatch(verve_core::AppCommand::Profile(
        verve_core::ProfileCommand::DeleteProfile {
            profile_id: entry.id.clone(),
            reply: Some(reply),
        },
    ))
    .await
    .unwrap();
    drop(cancelled);
    tokio::time::timeout(Duration::from_secs(15), async {
        while bus.local_backup(Action::Status).await.unwrap().running {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(bus.read_override_content(target()).await.unwrap(), revised);
    bus.delete_profile(entry.id.clone()).await.unwrap();
    let latest = bus
        .local_backup(Action::Status)
        .await
        .unwrap()
        .path
        .unwrap();
    assert_ne!(prior, latest);
    verve_core::sync::restore_encrypted_archive_from_file(&restored, secret, &latest).unwrap();
    assert_eq!(
        restored.read_profile_yaml(&entry.file_name).unwrap(),
        revised
    );
    handle.shutdown().await.unwrap();
}
