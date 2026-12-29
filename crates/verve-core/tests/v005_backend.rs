//! Headless `0.0.5` backend integration tests for `AppCoordinator`:
//! kernel settings (`log_level`, `unified_delay`, `auto_close_connections`, delay timeout),
//! dual-mode DNS overrides (`form` & `yaml`), GeoData updates, silent start, log retention,
//! local encrypted backup/restore, WebDAV snapshot lifecycle, app directories, update check,
//! and reset default settings.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use verve_compiler::CompilerPipeline;
use verve_config::{ConfigManager, DnsConfig, WebDavConfig};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, StaticUpdateChecker, UpdateCheckResult,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel, ProxyNode,
    ProxyTopology, RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_sync::InMemoryBackupBackend;
use verve_sys::{InMemoryAutoLaunchBackend, InMemorySystemProxyBackend};

#[derive(Default)]
struct V005MockKernel {
    close_all_calls: AtomicUsize,
    geodata_calls: AtomicUsize,
}

impl ProxyKernel for V005MockKernel {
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
        nodes.insert(
            "node-a".into(),
            ProxyNode {
                name: "node-a".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: Some(32),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "node-b".into(),
            ProxyNode {
                name: "node-b".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(48),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        Ok(ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("node-a".into()),
                fixed: None,
                all: vec!["node-a".into(), "node-b".into(), "DIRECT".into()],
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
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(40)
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

    async fn update_geodata(&self) -> Result<(), KernelError> {
        self.geodata_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        if id.is_none() {
            self.close_all_calls.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    async fn open_telemetry(&self, _kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        Ok(Box::pin(futures_util::stream::pending()))
    }
}

fn spawn_test_coordinator(
    dir: &Path,
) -> (
    verve_core::CoordinatorHandle<V005MockKernel>,
    Arc<V005MockKernel>,
    Arc<InMemoryBackupBackend>,
) {
    let manager = ConfigManager::open(dir).unwrap();
    let kernel = Arc::new(V005MockKernel::default());
    let backup = Arc::new(InMemoryBackupBackend::new());
    let updater = Arc::new(StaticUpdateChecker::new(UpdateCheckResult {
        current_version: "0.0.4".into(),
        latest_version: "0.0.5".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.0.5".into(),
        release_notes: Some("0.0.5 release notes".into()),
        published_at: Some("2026-12-01T00:00:00Z".into()),
        installer_asset: None,
    }));

    let handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v005-test"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            backup_backend: Some(backup.clone()),
            update_checker: Some(updater),
            ..Default::default()
        },
    )
    .unwrap();

    (handle, kernel, backup)
}

#[tokio::test]
async fn kernel_settings_dns_override_geodata_and_auto_close_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let (mut handle, kernel, _backup) = spawn_test_coordinator(dir.path());
    let bus = handle.bus().clone();

    bus.import_local_profile(
        "main",
        "Main",
        "mixed-port: 7890\nrules:\n  - MATCH,DIRECT\n",
        None,
    )
    .await
    .unwrap();
    bus.activate_profile("main").await.unwrap();

    // Auto-close enabled by default: select_proxy automatically closes connections.
    bus.select_proxy("Proxy", "node-b").await.unwrap();
    assert_eq!(kernel.close_all_calls.load(Ordering::SeqCst), 1);

    // Disable auto_close_connections explicitly: select_proxy must keep connections open.
    bus.update_kernel_settings(
        "info",
        true,
        false,
        "https://cp.cloudflare.com/generate_204",
        5_000,
    )
    .await
    .unwrap();
    bus.select_proxy("Proxy", "node-a").await.unwrap();
    assert_eq!(kernel.close_all_calls.load(Ordering::SeqCst), 1);

    // Re-enable unified_delay & auto_close_connections + update log_level & delay probe timeout.
    bus.update_kernel_settings(
        "debug",
        true,
        true,
        "https://cp.cloudflare.com/generate_204",
        3_500,
    )
    .await
    .unwrap();
    let syncable = handle.snapshot().settings.syncable.clone();
    assert_eq!(syncable.log_level, "debug");
    assert!(syncable.unified_delay);
    assert!(syncable.tcp_concurrent);
    assert!(syncable.auto_close_connections);
    assert_eq!(syncable.default_delay_test_timeout_ms, 3_500);

    // Now select_proxy automatically closes active connections again.
    bus.select_proxy("Proxy", "node-b").await.unwrap();
    assert_eq!(kernel.close_all_calls.load(Ordering::SeqCst), 2);

    // Enable DNS override in curated form mode and verify compiled YAML.
    let mut dns = DnsConfig::safe_defaults();
    dns.enabled = true;
    dns.mode = "form".into();
    dns.hosts.insert("corp.local".into(), "10.1.2.3".into());
    bus.update_dns_settings(dns).await.unwrap();
    let committed = bus.activate_profile("main").await.unwrap();
    assert!(committed.yaml.contains("unified-delay: true"));
    assert!(committed.yaml.contains("tcp-concurrent: true"));
    assert!(committed.yaml.contains("enhanced-mode: fake-ip"));
    assert!(committed.yaml.contains("corp.local: 10.1.2.3"));

    // Invalid raw DNS YAML is rejected cleanly without mutating persisted settings.
    let mut bad_dns = handle.snapshot().settings.syncable.dns.clone();
    bad_dns.mode = "yaml".into();
    bad_dns.raw_yaml = "nameserver:\n  - [unclosed".into();
    let err = bus
        .update_dns_settings(bad_dns)
        .await
        .expect_err("malformed DNS YAML must fail");
    assert!(matches!(err, CoreError::Compile(_)));
    assert_eq!(handle.snapshot().settings.syncable.dns.mode, "form");

    // Valid raw DNS YAML mode compiles cleanly.
    let mut yaml_dns = handle.snapshot().settings.syncable.dns.clone();
    yaml_dns.mode = "yaml".into();
    yaml_dns.raw_yaml = "enhanced-mode: redir-host\nnameserver:\n  - 8.8.4.4\n".into();
    bus.update_dns_settings(yaml_dns).await.unwrap();
    let committed_yaml = bus.activate_profile("main").await.unwrap();
    assert!(committed_yaml.yaml.contains("enhanced-mode: redir-host"));
    assert!(committed_yaml.yaml.contains("8.8.4.4"));

    // GeoData update forwards to ProxyKernel::update_geodata.
    bus.update_geodata().await.unwrap();
    assert_eq!(kernel.geodata_calls.load(Ordering::SeqCst), 1);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn silent_start_logs_directories_updater_and_reset_defaults_work() {
    let dir = tempfile::tempdir().unwrap();
    let (mut handle, _kernel, _backup) = spawn_test_coordinator(dir.path());
    let bus = handle.bus().clone();

    bus.set_silent_start(true).await.unwrap();
    assert!(handle.snapshot().settings.local.silent_start);

    let removed = bus.set_log_retention_days(14).await.unwrap();
    assert_eq!(removed, 0);
    assert_eq!(handle.snapshot().settings.syncable.log_retention_days, 14);
    assert_eq!(bus.cleanup_logs_now().await.unwrap(), 0);

    let dirs = bus.get_app_directories().await.unwrap();
    assert_eq!(dirs.data_dir, dir.path());
    assert!(dirs.logs_dir.is_dir());
    assert!(dirs.runtime_dir.is_dir());

    let update = bus.check_for_updates().await.unwrap();
    assert!(update.has_update);
    assert_eq!(update.latest_version, "0.0.5");

    // Mutate settings + import a profile, then reset preserving profiles.
    bus.import_local_profile("p1", "Profile 1", "mixed-port: 7890\n", None)
        .await
        .unwrap();
    bus.update_network_settings(19000, true, true, vec!["localhost".into()])
        .await
        .unwrap();
    assert_eq!(handle.snapshot().settings.syncable.mixed_port, 19000);

    bus.reset_default_settings(true).await.unwrap();
    let after_preserve = handle.snapshot().settings.syncable.clone();
    assert_eq!(after_preserve.mixed_port, 7897);
    assert!(!after_preserve.allow_lan);
    assert_eq!(after_preserve.profiles.len(), 1);

    // Full reset clears profiles too.
    bus.reset_default_settings(false).await.unwrap();
    assert!(handle.snapshot().settings.syncable.profiles.is_empty());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_and_webdav_encrypted_backup_and_restore_preserve_local_config() {
    let dir = tempfile::tempdir().unwrap();
    let export_dir = tempfile::tempdir().unwrap();
    let (mut handle, _kernel, backup_backend) = spawn_test_coordinator(dir.path());
    let bus = handle.bus().clone();

    // Configure syncable state + local machine settings.
    bus.import_local_profile("p1", "Work", "mixed-port: 7890\n", None)
        .await
        .unwrap();
    bus.update_network_settings(18080, true, false, vec![])
        .await
        .unwrap();
    bus.set_silent_start(true).await.unwrap();

    // 1. Export local backup -> mutate -> restore -> verify restored + local untouched.
    let archive_path = export_dir.path().join("backup.verve-backup");
    let meta = bus
        .export_local_backup(&archive_path, "vault-pass")
        .await
        .unwrap();
    assert!(archive_path.is_file());
    assert!(meta.size_bytes > 0);

    bus.update_network_settings(9999, false, false, vec![])
        .await
        .unwrap();
    assert_eq!(handle.snapshot().settings.syncable.mixed_port, 9999);

    // Wrong passphrase fails cleanly.
    assert!(
        bus.restore_local_backup(&archive_path, "wrong")
            .await
            .is_err()
    );
    assert_eq!(handle.snapshot().settings.syncable.mixed_port, 9999);

    // Correct passphrase restores mixed_port = 18080 and keeps silent_start = true.
    bus.restore_local_backup(&archive_path, "vault-pass")
        .await
        .unwrap();
    assert_eq!(handle.snapshot().settings.syncable.mixed_port, 18080);
    assert!(handle.snapshot().settings.local.silent_start);

    // 2. WebDAV settings + test + backup + list + restore + delete (via injected InMemoryBackupBackend).
    let webdav = WebDavConfig {
        enabled: true,
        url: "https://dav.example.com/dav".into(),
        username: "alice".into(),
        password: "pw".into(),
        remote_dir: "/verve-backups".into(),
        backup_passphrase: "cloud-pass".into(),
        auto_sync_interval_mins: Some(30),
        use_proxy: false,
    };
    bus.update_webdav_settings(webdav.clone()).await.unwrap();
    bus.test_webdav_connection(webdav).await.unwrap();

    let remote_meta = bus.webdav_backup_now(None).await.unwrap();
    assert_eq!(backup_backend.len(), 1);
    let listed = bus.webdav_list_snapshots().await.unwrap();
    assert_eq!(listed, vec![remote_meta.clone()]);

    bus.update_network_settings(7777, false, false, vec![])
        .await
        .unwrap();
    bus.webdav_restore_snapshot(&remote_meta.id, None)
        .await
        .unwrap();
    assert_eq!(handle.snapshot().settings.syncable.mixed_port, 18080);

    bus.webdav_delete_snapshot(&remote_meta.id).await.unwrap();
    assert!(bus.webdav_list_snapshots().await.unwrap().is_empty());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn updater_boot_autocheck_skip_download_verify_and_nsis_install_lifecycle() {
    use verve_core::{RecordingUpdateInstaller, StaticUpdateDownloader, UpdateAsset, UpdateStage};

    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let kernel = Arc::new(V005MockKernel::default());
    let payload = b"MZ-stub-nsis-installer-payload".to_vec();
    let installer = Arc::new(RecordingUpdateInstaller::default());
    let downloader = Arc::new(StaticUpdateDownloader::new(payload.clone()));

    let release = UpdateCheckResult {
        current_version: "0.0.5".into(),
        latest_version: "0.1.0".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.1.0".into(),
        release_notes: Some("## 0.1.0\n- Locked Windows NSIS installer\n- Full in-app updater".into()),
        published_at: Some("2026-12-01T12:00:00Z".into()),
        installer_asset: Some(UpdateAsset {
            name: "Verve-0.1.0-windows-x64-setup.exe".into(),
            download_url: "https://github.com/wangdiandao/verve/releases/download/v0.1.0/Verve-0.1.0-windows-x64-setup.exe".into(),
            size_bytes: Some(payload.len() as u64),
            sha256: None,
            checksum_url: None,
        }),
    };

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("updater-lifecycle"),
            auto_check_updates_on_boot: true,
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            update_checker: Some(Arc::new(StaticUpdateChecker::new(release.clone()))),
            update_downloader: Some(downloader),
            update_installer: Some(Arc::clone(&installer) as Arc<dyn verve_core::UpdateInstaller>),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Boot auto-check populates RuntimeSlice::update automatically when auto_check_updates is true.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let snap = handle.snapshot();
        if snap.runtime.update.stage == UpdateStage::Available {
            assert!(snap.runtime.update.triggered_automatically);
            assert_eq!(snap.runtime.update.latest.as_ref(), Some(&release));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for boot auto-check; stage={:?}",
            snap.runtime.update.stage
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let bus = handle.bus().clone();

    // 2. Auto-check toggle & skip version persist cleanly to local.toml.
    bus.set_auto_check_updates(false).await.unwrap();
    bus.set_skipped_update_version(Some("v0.1.0".into()))
        .await
        .unwrap();
    assert!(!handle.snapshot().settings.local.auto_check_updates);
    assert_eq!(
        handle
            .snapshot()
            .settings
            .local
            .skipped_update_version
            .as_deref(),
        Some("0.1.0")
    );
    bus.set_auto_check_updates(true).await.unwrap();
    bus.set_skipped_update_version(None).await.unwrap();
    assert!(handle.snapshot().settings.local.auto_check_updates);
    assert_eq!(
        handle.snapshot().settings.local.skipped_update_version,
        None
    );

    // 3. Download writes the NSIS installer into runtime/updates and transitions to ReadyToInstall.
    let downloaded_path = bus.download_update().await.unwrap();
    assert!(downloaded_path.is_file());
    assert_eq!(std::fs::read(&downloaded_path).unwrap(), payload);
    assert_eq!(
        handle.snapshot().runtime.update.stage,
        UpdateStage::ReadyToInstall {
            installer_path: downloaded_path.clone(),
        }
    );

    // 4. Install hands off to UpdateInstaller and transitions to Installing.
    bus.install_update().await.unwrap();
    assert_eq!(installer.launched_paths(), vec![downloaded_path]);
    assert_eq!(
        handle.snapshot().runtime.update.stage,
        UpdateStage::Installing
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_clears_stale_skipped_update_version_and_preserves_future_version() {
    // 1. Stale skipped version (older than current version) is cleared on startup & persisted.
    let stale_dir = tempfile::tempdir().unwrap();
    let stale_mgr = ConfigManager::open(stale_dir.path()).unwrap();
    let mut local = stale_mgr.load_local().unwrap();
    local.skipped_update_version = Some("0.3.0".to_owned());
    stale_mgr.save_local(&local).unwrap();

    let mut stale_handle = AppCoordinator::spawn(
        ConfigManager::open(stale_dir.path()).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(V005MockKernel::default()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v005-clear-stale-skip"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        stale_handle
            .snapshot()
            .settings
            .local
            .skipped_update_version,
        None
    );
    assert_eq!(
        ConfigManager::open(stale_dir.path())
            .unwrap()
            .load_local()
            .unwrap()
            .skipped_update_version,
        None
    );
    stale_handle.shutdown().await.unwrap();

    // 2. Future skipped version (> current version) is preserved across startup.
    let future_dir = tempfile::tempdir().unwrap();
    let future_mgr = ConfigManager::open(future_dir.path()).unwrap();
    let mut future_local = future_mgr.load_local().unwrap();
    future_local.skipped_update_version = Some("99.0.0".to_owned());
    future_mgr.save_local(&future_local).unwrap();

    let mut future_handle = AppCoordinator::spawn(
        ConfigManager::open(future_dir.path()).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(V005MockKernel::default()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("v005-keep-future-skip"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        future_handle
            .snapshot()
            .settings
            .local
            .skipped_update_version
            .as_deref(),
        Some("99.0.0")
    );
    future_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_cancelled_update_download_cannot_clobber_restarted_download() {
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;
    use verve_core::{
        UpdateAsset, UpdateDownloadProgressFn, UpdateDownloader, UpdateProgress, UpdateStage,
    };

    struct RotatingChecker(UpdateCheckResult, AtomicUsize);
    impl verve_core::UpdateChecker for RotatingChecker {
        fn check_latest<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>>
        {
            let n = self.1.fetch_add(1, Ordering::SeqCst);
            let mut release = self.0.clone();
            release.latest_version = format!("0.1.{n}");
            release.release_url = release
                .release_url
                .replace("0.1.0", &release.latest_version);
            release.release_notes = Some(format!("notes {n}"));
            let asset = release.installer_asset.as_mut().unwrap();
            asset.name = asset.name.replace("0.1.0", &release.latest_version);
            asset.download_url = asset.download_url.replace("0.1.0", &release.latest_version);
            Box::pin(async move { Ok(release) })
        }
    }

    struct GatedUpdateDownloader {
        attempt: AtomicUsize,
        first_started: Arc<Notify>,
        release_first_after_cancel: Arc<Notify>,
        second_started: Arc<Notify>,
        emit_second_progress: Arc<Notify>,
        second_cancelled: Arc<Notify>,
    }

    impl UpdateDownloader for GatedUpdateDownloader {
        fn download_installer<'a>(
            &'a self,
            asset: &'a UpdateAsset,
            dest_dir: &'a Path,
            cancel: CancellationToken,
            on_progress: UpdateDownloadProgressFn,
        ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>> {
            let attempt = self.attempt.fetch_add(1, Ordering::SeqCst) + 1;
            let first_started = Arc::clone(&self.first_started);
            let release_first_after_cancel = Arc::clone(&self.release_first_after_cancel);
            let second_started = Arc::clone(&self.second_started);
            let emit_second_progress = Arc::clone(&self.emit_second_progress);
            let second_cancelled = Arc::clone(&self.second_cancelled);
            let dest_dir = dest_dir.to_path_buf();
            let asset_name = asset.name.clone();

            Box::pin(async move {
                match attempt {
                    1 => {
                        first_started.notify_one();
                        cancel.cancelled().await;
                        // Stay alive until download #2 is already active, then emit stale progress
                        // and finish with cancellation to exercise the re-entrancy race.
                        release_first_after_cancel.notified().await;
                        on_progress(UpdateProgress {
                            downloaded_bytes: 9999,
                            total_bytes: Some(9999),
                        });
                        Err(CoreError::UpdateCheck("update download cancelled".into()))
                    }
                    2 => {
                        second_started.notify_one();
                        emit_second_progress.notified().await;
                        on_progress(UpdateProgress {
                            downloaded_bytes: 42,
                            total_bytes: Some(100),
                        });
                        cancel.cancelled().await;
                        second_cancelled.notify_one();
                        Err(CoreError::UpdateCheck("update download cancelled".into()))
                    }
                    _ => {
                        tokio::fs::create_dir_all(&dest_dir).await.unwrap();
                        let path = dest_dir.join(asset_name);
                        tokio::fs::write(&path, b"installer-v3").await.unwrap();
                        Ok(path)
                    }
                }
            })
        }
    }

    let first_started = Arc::new(Notify::new());
    let release_first_after_cancel = Arc::new(Notify::new());
    let second_started = Arc::new(Notify::new());
    let emit_second_progress = Arc::new(Notify::new());
    let second_cancelled = Arc::new(Notify::new());
    let downloader = Arc::new(GatedUpdateDownloader {
        attempt: AtomicUsize::new(0),
        first_started: Arc::clone(&first_started),
        release_first_after_cancel: Arc::clone(&release_first_after_cancel),
        second_started: Arc::clone(&second_started),
        emit_second_progress: Arc::clone(&emit_second_progress),
        second_cancelled: Arc::clone(&second_cancelled),
    });

    let release = UpdateCheckResult {
        current_version: "0.0.5".into(),
        latest_version: "0.1.0".into(),
        has_update: true,
        release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.1.0".into(),
        release_notes: None,
        published_at: None,
        installer_asset: Some(UpdateAsset {
            name: "Verve-0.1.0-windows-x64-setup.exe".into(),
            download_url: "https://github.com/wangdiandao/verve/releases/download/v0.1.0/Verve-0.1.0-windows-x64-setup.exe".into(),
            size_bytes: Some(100),
            sha256: None,
            checksum_url: None,
        }),
    };

    let dir = tempfile::tempdir().unwrap();
    let mut handle = AppCoordinator::spawn(
        ConfigManager::open(dir.path()).unwrap(),
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(V005MockKernel::default()),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("updater-download-race"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            update_checker: Some(Arc::new(RotatingChecker(release, AtomicUsize::new(0)))),
            update_downloader: Some(downloader),
            ..Default::default()
        },
    )
    .unwrap();
    let bus = handle.bus().clone();

    let selected = bus.check_for_updates().await.unwrap();

    // Start download #1 and wait until it is executing.
    let bus_1 = bus.clone();
    let dl1 = tokio::spawn(async move { bus_1.download_update().await });
    first_started.notified().await;
    let newer = bus.check_for_updates().await.unwrap();
    assert_ne!(newer, selected);
    assert_eq!(
        handle.snapshot().runtime.update.latest.as_ref(),
        Some(&selected)
    );

    // Re-enter with download #2 while #1 is still winding down; this cancels #1 and starts #2.
    let bus_2 = bus.clone();
    let dl2 = tokio::spawn(async move { bus_2.download_update().await });
    second_started.notified().await;

    // Release #1 so its stale progress callback and stale `UpdateDownloaded` arrive while #2 is active.
    release_first_after_cancel.notify_one();
    let first_res = dl1.await.unwrap();
    assert!(first_res.is_err(), "cancelled first download must error");

    // Synchronize on the coordinator loop to guarantee stale `InternalEvent::UpdateDownloaded` has been processed.
    let _ = bus.get_app_directories().await.unwrap();
    assert_eq!(
        handle.snapshot().runtime.update.stage,
        UpdateStage::Downloading {
            downloaded_bytes: 0,
            total_bytes: Some(100),
        },
        "stale cancelled download must neither reset stage nor overwrite progress"
    );

    // Download #2 must still advance progress normally.
    emit_second_progress.notify_one();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let stage = handle.snapshot().runtime.update.stage.clone();
        if stage
            == (UpdateStage::Downloading {
                downloaded_bytes: 42,
                total_bytes: Some(100),
            })
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "download #2 progress stalled; stage={stage:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Download #2's cancellation token must still be live and cancellable.
    bus.cancel_update_download().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), second_cancelled.notified())
        .await
        .expect("cancelling download #2 must reach its cancellation token");
    assert!(dl2.await.unwrap().is_err());
    assert_eq!(
        handle.snapshot().runtime.update.stage,
        UpdateStage::Available
    );

    let next = bus.check_for_updates().await.unwrap();
    assert_ne!(next, selected);
    assert_eq!(
        handle.snapshot().runtime.update.latest.as_ref(),
        Some(&next)
    );

    // A third download after cancellation still completes cleanly.
    let path = bus.download_update().await.unwrap();
    assert!(path.is_file());
    assert!(path.ends_with(&next.installer_asset.as_ref().unwrap().name));
    assert_ne!(bus.check_for_updates().await.unwrap(), next);
    assert_eq!(
        handle.snapshot().runtime.update.latest.as_ref(),
        Some(&next)
    );
    assert_eq!(
        handle.snapshot().runtime.update.stage,
        UpdateStage::ReadyToInstall {
            installer_path: path,
        }
    );

    handle.shutdown().await.unwrap();
}
