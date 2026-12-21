//! Headless integration tests for B10: automatic `pre-restore-*` safety snapshots before
//! local and WebDAV restores, unified 5-per-kind retention across `pre-restore-*` and `import-*`
//! without touching manual backups, one-click Undo Restore without recursive snapshot generation,
//! and startup hydration of `RuntimeSlice::latest_undo_restore_snapshot`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use verve_core::compiler::CompilerPipeline;
use verve_core::config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigManager, WebDavConfig,
};
use verve_core::kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
use verve_core::sync::{
    ARCHIVE_FORMAT_VERSION, ArchiveKdfParams, BackupBackend, InMemoryBackupBackend,
    KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND, LocalSafetySnapshotKind, PRE_RESTORE_SNAPSHOT_PREFIX,
    create_encrypted_archive_with_params,
};
use verve_core::sys::{InMemoryAutoLaunchBackend, InMemorySystemProxyBackend};
use verve_core::{
    AppCoordinator, ClientImportPart, ClientImportPlan, CoordinatorConfig, CoordinatorHandle,
    ImportClient,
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

fn spawn_test_coordinator(
    data_dir: &Path,
    backend: Option<Arc<InMemoryBackupBackend>>,
) -> CoordinatorHandle<NoopKernel> {
    let mut cfg = CoordinatorConfig {
        control_endpoint: ControlEndpoint::default_for_session("restore-undo-test"),
        system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
        auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::default())),
        ..Default::default()
    };
    if let Some(b) = backend {
        cfg.backup_backend = Some(b);
    }
    AppCoordinator::spawn(
        ConfigManager::open(data_dir).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        cfg,
    )
    .expect("spawn test coordinator")
}

fn make_backup_archive_file(
    dest: &Path,
    port: u16,
    profile_name: &str,
    passphrase: &str,
) -> (Vec<u8>, verve_core::sync::BackupMeta) {
    let src_dir = tempfile::tempdir().unwrap();
    let src = ConfigManager::open(src_dir.path()).unwrap();
    let file_name = format!("{profile_name}.yaml");
    let mut cfg = verve_core::config::SyncableConfig {
        mixed_port: port,
        active_profile_id: Some(profile_name.into()),
        ..Default::default()
    };
    cfg.profiles.push(verve_core::config::ProfileEntry {
        id: profile_name.into(),
        name: format!("Restored {profile_name}"),
        source: verve_core::config::ProfileSource::Local,
        file_name: file_name.clone(),
        merge_file_name: None,
        script_file_name: None,
    });
    src.save_syncable(&cfg).unwrap();
    src.write_profile_yaml(
        &file_name,
        &format!("mixed-port: {port}\nproxies:\n  - name: {profile_name}\n"),
    )
    .unwrap();
    let (bytes, meta) =
        create_encrypted_archive_with_params(&src, passphrase, ArchiveKdfParams::fast_for_tests())
            .unwrap();
    std::fs::write(dest, &bytes).unwrap();
    (bytes, meta)
}

#[tokio::test]
async fn local_and_webdav_restore_create_pre_restore_snapshot_and_undo_restores_cleanly() {
    assert_eq!(ARCHIVE_FORMAT_VERSION, 1);
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);
    assert_eq!(KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND, 5);

    let data_dir = tempfile::tempdir().unwrap();
    let archive_dir = tempfile::tempdir().unwrap();
    let local_backup_file = archive_dir.path().join("backup-local.verve-backup");
    let (_local_bytes, _) =
        make_backup_archive_file(&local_backup_file, 18080, "from-local", "pass-1");

    let webdav_backup_file = archive_dir.path().join("backup-webdav.verve-backup");
    let (webdav_bytes, remote_meta) =
        make_backup_archive_file(&webdav_backup_file, 19090, "from-webdav", "pass-2");

    let backend = Arc::new(InMemoryBackupBackend::default());
    backend
        .push_snapshot(&webdav_bytes, &remote_meta)
        .await
        .expect("seed remote snapshot");

    // Seed original user state (port 17777 + original profile) before spawning coordinator.
    let orig_profile_id = "orig-profile".to_owned();
    {
        let mgr = ConfigManager::open(data_dir.path()).unwrap();
        let mut orig_cfg = verve_core::config::SyncableConfig {
            mixed_port: 17777,
            active_profile_id: Some(orig_profile_id.clone()),
            ..Default::default()
        };
        orig_cfg.profiles.push(verve_core::config::ProfileEntry {
            id: orig_profile_id.clone(),
            name: "Original".into(),
            source: verve_core::config::ProfileSource::Local,
            file_name: "orig-profile.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
        });
        mgr.save_syncable(&orig_cfg).unwrap();
        mgr.write_profile_yaml(
            "orig-profile.yaml",
            "mixed-port: 17777\nproxies:\n  - name: orig\n",
        )
        .unwrap();
    }

    let mut handle = spawn_test_coordinator(data_dir.path(), Some(Arc::clone(&backend)));
    let bus = handle.bus();

    assert!(
        handle
            .snapshots()
            .snapshot()
            .runtime
            .latest_undo_restore_snapshot
            .is_none()
    );

    // Wrong passphrase must fail WITHOUT creating a safety snapshot.
    let err = bus
        .restore_local_backup(&local_backup_file, "wrong-pass")
        .await
        .expect_err("wrong passphrase must fail");
    assert!(!err.to_string().is_empty());
    assert!(bus.list_local_safety_snapshots().await.unwrap().is_empty());
    assert!(
        handle
            .snapshots()
            .snapshot()
            .runtime
            .latest_undo_restore_snapshot
            .is_none()
    );

    // 1. Local encrypted archive restore creates `pre-restore-*` and projects it on RuntimeSlice.
    bus.restore_local_backup(&local_backup_file, "pass-1")
        .await
        .expect("local restore succeeds");
    let snap_after_local = handle.snapshots().snapshot();
    assert_eq!(snap_after_local.settings.syncable.mixed_port, 18080);
    assert_eq!(
        snap_after_local
            .settings
            .syncable
            .active_profile_id
            .as_deref(),
        Some("from-local")
    );
    let undo_local = snap_after_local
        .runtime
        .latest_undo_restore_snapshot
        .clone()
        .expect("local restore must publish latest_undo_restore_snapshot");
    assert_eq!(undo_local.kind, LocalSafetySnapshotKind::PreRestore);
    assert!(undo_local.id.starts_with(PRE_RESTORE_SNAPSHOT_PREFIX));

    // One-click Undo Restore reverts to original config WITHOUT creating a recursive snapshot
    // and clears `latest_undo_restore_snapshot`.
    bus.restore_local_safety_snapshot(&undo_local.id)
        .await
        .expect("undo local restore succeeds");
    let snap_after_undo = handle.snapshots().snapshot();
    assert_eq!(snap_after_undo.settings.syncable.mixed_port, 17777);
    assert_eq!(
        snap_after_undo
            .settings
            .syncable
            .active_profile_id
            .as_deref(),
        Some(orig_profile_id.as_str())
    );
    assert!(
        snap_after_undo
            .runtime
            .latest_undo_restore_snapshot
            .is_none(),
        "latest_undo_restore_snapshot must clear once that snapshot is undone"
    );
    let snapshots_after_undo = bus.list_local_safety_snapshots().await.unwrap();
    assert_eq!(
        snapshots_after_undo.len(),
        1,
        "undo restore must not create a recursive pre-restore snapshot"
    );

    // 2. WebDAV remote restore also creates a `pre-restore-*` snapshot and supports undo.
    let wd = WebDavConfig {
        url: "https://dav.example.test/verve".into(),
        backup_passphrase: "pass-2".into(),
        ..Default::default()
    };
    bus.update_webdav_settings(wd).await.unwrap();
    bus.webdav_restore_snapshot(&remote_meta.id, None)
        .await
        .expect("webdav restore succeeds");
    let snap_after_webdav = handle.snapshots().snapshot();
    assert_eq!(snap_after_webdav.settings.syncable.mixed_port, 19090);
    let undo_webdav = snap_after_webdav
        .runtime
        .latest_undo_restore_snapshot
        .clone()
        .expect("webdav restore must publish latest_undo_restore_snapshot");
    assert_eq!(undo_webdav.kind, LocalSafetySnapshotKind::PreRestore);
    assert_ne!(undo_webdav.id, undo_local.id);

    // Restart coordinator BEFORE undoing to verify startup hydration of `latest_undo_restore_snapshot`.
    handle.shutdown().await.unwrap();
    let mut restarted = spawn_test_coordinator(data_dir.path(), Some(Arc::clone(&backend)));
    let hydrated = restarted
        .snapshots()
        .snapshot()
        .runtime
        .latest_undo_restore_snapshot
        .clone()
        .expect("startup must hydrate newest pre-restore snapshot");
    assert_eq!(hydrated.id, undo_webdav.id);

    // Undo WebDAV restore after restart brings original port 17777 back.
    restarted
        .bus()
        .restore_local_safety_snapshot(&hydrated.id)
        .await
        .expect("undo webdav restore after restart");
    assert_eq!(
        restarted
            .snapshots()
            .snapshot()
            .settings
            .syncable
            .mixed_port,
        17777
    );

    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn unified_retention_keeps_five_each_for_pre_restore_and_import_and_preserves_manual_backups()
{
    let data_dir = tempfile::tempdir().unwrap();
    let archive_dir = tempfile::tempdir().unwrap();
    let backup_file = archive_dir.path().join("b.verve-backup");
    let (_, _) = make_backup_archive_file(&backup_file, 18111, "restored-p", "pass");

    let mut handle = spawn_test_coordinator(data_dir.path(), None);
    let bus = handle.bus();

    // Plant manual backup file & manual directory inside `backups/`.
    let backups_dir = bus.get_app_directories().await.unwrap().backups_dir;
    std::fs::create_dir_all(&backups_dir).unwrap();
    let manual_file = backups_dir.join("user-manual.verve-backup");
    std::fs::write(&manual_file, b"manual-archive").unwrap();
    let manual_dir = backups_dir.join("user-manual-copy");
    std::fs::create_dir_all(&manual_dir).unwrap();
    std::fs::write(manual_dir.join("readme.txt"), b"do not delete").unwrap();

    // Trigger 7 local restores -> must retain exactly 5 `pre-restore-*` snapshots.
    for _ in 0..7 {
        bus.restore_local_backup(&backup_file, "pass")
            .await
            .expect("restore succeeds");
    }

    // Trigger 7 client imports (empty parts still captures pre-import backup) -> must retain
    // exactly 5 `import-*` snapshots independently of `pre-restore-*`.
    let empty_plan = ClientImportPlan {
        client: ImportClient::ClashVergeRev,
        source_dir: archive_dir.path().to_path_buf(),
        profiles: Vec::new(),
        global_merge: None,
        global_script: None,
        dns: None,
        network: None,
        preferences: None,
        notes: Vec::new(),
    };
    let empty_parts: BTreeSet<ClientImportPart> = BTreeSet::new();
    for _ in 0..7 {
        let report = bus
            .apply_client_import(empty_plan.clone(), empty_parts.clone())
            .await
            .expect("apply_client_import succeeds");
        assert!(report.backup_dir.is_dir());
    }

    let all = bus.list_local_safety_snapshots().await.unwrap();
    let pre_restore_count = all
        .iter()
        .filter(|s| s.kind == LocalSafetySnapshotKind::PreRestore)
        .count();
    let import_count = all
        .iter()
        .filter(|s| s.kind == LocalSafetySnapshotKind::Import)
        .count();
    assert_eq!(pre_restore_count, KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND);
    assert_eq!(import_count, KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND);

    // Manual backups are untouched.
    assert!(manual_file.is_file());
    assert!(manual_dir.join("readme.txt").is_file());

    handle.shutdown().await.unwrap();
}
