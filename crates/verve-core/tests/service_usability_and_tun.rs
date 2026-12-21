//! Headless integration tests for privileged service usability & TUN activation closure (B7):
//! - Advisory `service:receipt` in `state.db` `kv_meta` (v1 schema, no standalone JSON file)
//!   detecting same-path `mihomo.exe` digest changes as `ServiceDriftReason::KernelDigestChanged`.
//! - Immediate service re-probe on `set_mihomo_binary_path` and all 5 `ServiceDriftReason` variants.
//! - Typed `TunUnavailableReason::{ServiceNotInstalled, ServiceNeedsRepair}` and atomic
//!   `ServiceControlAction::InstallAndEnableTun` with clean rollback on install failure/UAC cancel.
//! - Portable cross-machine `RecoveryAction::SwitchToDirectMode` fallback when `verve-service` is missing.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use verve_compiler::CompilerPipeline;
use verve_config::{
    CURRENT_STATE_DB_SCHEMA_VERSION, ConfigManager, KV_META_SERVICE_RECEIPT_KEY, StateStore,
};
use verve_core::{
    AppCoordinator, CoordinatorConfig, CoreError, RecoveryAction, RuntimeFaultCode,
    ServiceControlAction, ServiceControlBackend, ServiceDriftReason, ServiceErrorKind,
    ServiceStatus, TunUnavailableReason,
};
use verve_kernel::{
    ConfigDiagnostic, DaemonIpcSupervisor, DirectProcessSupervisor, KernelCapabilities,
    KernelError, KernelSupervisor, ProviderKind, ProxyGroup, ProxyGroupKind, ProxyKernel,
    ProxyNode, ProxyTopology, RemoteKernelStatus, RemoteServiceInfo, RemoteServicePolicy,
    RuleSnapshot, ServiceIpcClient, StagedRuntimePaths, TelemetryKind, TelemetryStream,
};
use verve_protocol::{PROTOCOL_VERSION, default_feature_flags};
use verve_sys::InMemorySystemProxyBackend;

const WAIT: Duration = Duration::from_secs(5);

async fn wait_until(mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    pred()
}

#[derive(Default)]
struct MockKernelState {
    tun_active: Mutex<Option<bool>>,
}

#[derive(Clone, Default)]
struct MockKernel {
    state: Arc<MockKernelState>,
}

impl ProxyKernel for MockKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        Ok(Some("Mihomo Meta v1.19.35".into()))
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn patch_config(&self, patch: &serde_json::Value) -> Result<(), KernelError> {
        if let Some(en) = patch
            .get("tun")
            .and_then(|t| t.get("enable"))
            .and_then(serde_json::Value::as_bool)
        {
            *self.state.tun_active.lock().unwrap() = Some(en);
        }
        Ok(())
    }

    async fn fetch_tun_active(&self) -> Result<Option<bool>, KernelError> {
        Ok(*self.state.tun_active.lock().unwrap())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "node-a".into(),
            ProxyNode {
                name: "node-a".into(),
                protocol: "ss".into(),
                udp: true,
                latest_delay_ms: None,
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
                all: vec!["node-a".into()],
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
        Ok(15)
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

struct ConfigurableService {
    installed: AtomicBool,
    running: AtomicBool,
    next_pid: AtomicU32,
    service_version: Mutex<String>,
    policy: Mutex<Option<RemoteServicePolicy>>,
    forced_error: Mutex<Option<ServiceErrorKind>>,
    fail_install: AtomicBool,
    installed_hashes: Mutex<Vec<String>>,
    installed_dirs: Mutex<Vec<PathBuf>>,
    /// When `true`, `HandshakeAck` only reports `pinned_sha256_count` (never raw digests),
    /// matching the real `verve-protocol` wire contract.
    hide_raw_hashes_in_policy: AtomicBool,
}

impl ConfigurableService {
    fn new(installed: bool) -> Arc<Self> {
        Arc::new(Self {
            installed: AtomicBool::new(installed),
            running: AtomicBool::new(false),
            next_pid: AtomicU32::new(6100),
            service_version: Mutex::new(env!("CARGO_PKG_VERSION").to_owned()),
            policy: Mutex::new(None),
            forced_error: Mutex::new(None),
            fail_install: AtomicBool::new(false),
            installed_hashes: Mutex::new(Vec::new()),
            installed_dirs: Mutex::new(Vec::new()),
            hide_raw_hashes_in_policy: AtomicBool::new(true),
        })
    }
}

impl ServiceIpcClient for ConfigurableService {
    fn start_remote<'a>(
        &'a self,
        _kernel_id: &'a str,
        _bin_path: &'a Path,
        _work_dir: &'a Path,
        _config_path: &'a Path,
        _ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "service not installed".into(),
                });
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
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

    fn restart_remote<'a>(
        &'a self,
        _config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            self.running.store(true, Ordering::SeqCst);
            Ok(pid)
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        _max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "service not installed".into(),
                });
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteKernelStatus {
                running,
                pid: running.then(|| self.next_pid.load(Ordering::SeqCst)),
                ctrl_endpoint: None,
            })
        })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(kind) = *self.forced_error.lock().unwrap() {
                return Err(KernelError::ServiceIpc {
                    kind,
                    message: format!("simulated {kind:?}"),
                });
            }
            if !self.installed.load(Ordering::SeqCst) {
                return Err(KernelError::ServiceIpc {
                    kind: ServiceErrorKind::Unreachable,
                    message: "service not installed".into(),
                });
            }
            let running = self.running.load(Ordering::SeqCst);
            Ok(RemoteServiceInfo {
                protocol_version: Some(PROTOCOL_VERSION),
                service_version: Some(self.service_version.lock().unwrap().clone()),
                feature_flags: default_feature_flags(),
                supports_stage_runtime: true,
                supports_graceful_stop: true,
                status: RemoteKernelStatus {
                    running,
                    pid: running.then(|| self.next_pid.load(Ordering::SeqCst)),
                    ctrl_endpoint: None,
                },
                last_exit_reason: None,
                restart_count: 0,
                staged_config_path: None,
                policy: self.policy.lock().unwrap().clone(),
            })
        })
    }

    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        Box::pin(async move {
            Ok(Some(StagedRuntimePaths {
                config_path: config_path.to_path_buf(),
                work_dir: work_dir.to_path_buf(),
            }))
        })
    }
}

struct ConfigurableServiceBackend {
    svc: Arc<ConfigurableService>,
    kernel: Arc<MockKernel>,
}

impl ServiceControlBackend for ConfigurableServiceBackend {
    fn install_service<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        self.install_service_with_options(trusted_dirs, &[])
    }
    fn install_service_with_options<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
        allowed_sha256: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        let trusted_dirs = trusted_dirs.to_vec();
        let allowed_sha256 = allowed_sha256.to_vec();
        Box::pin(async move {
            if self.svc.fail_install.load(Ordering::SeqCst) {
                return Err(CoreError::Sys(verve_sys::SysError::Elevation(
                    "UAC cancelled by user".into(),
                )));
            }
            *self.svc.installed_dirs.lock().unwrap() = trusted_dirs.clone();
            *self.svc.installed_hashes.lock().unwrap() = allowed_sha256.clone();
            *self.svc.forced_error.lock().unwrap() = None;
            *self.svc.service_version.lock().unwrap() = env!("CARGO_PKG_VERSION").to_owned();
            let exposed_hashes = if self.svc.hide_raw_hashes_in_policy.load(Ordering::SeqCst) {
                Vec::new()
            } else {
                allowed_sha256.clone()
            };
            *self.svc.policy.lock().unwrap() = Some(RemoteServicePolicy {
                trusted_dirs,
                allow_sha256: exposed_hashes,
                pinned_sha256_count: u32::try_from(allowed_sha256.len()).unwrap_or(u32::MAX),
                runtime_dir: None,
            });
            self.svc.installed.store(true, Ordering::SeqCst);
            *self.kernel.state.tun_active.lock().unwrap() = Some(true);
            Ok(())
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            self.svc.installed.store(false, Ordering::SeqCst);
            self.svc.running.store(false, Ordering::SeqCst);
            *self.svc.policy.lock().unwrap() = None;
            Ok(())
        })
    }
}

#[tokio::test]
async fn service_receipt_in_kv_meta_detects_same_path_digest_change_and_stays_v1() {
    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("custom-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin_path = bin_dir.join(if cfg!(windows) {
        "mihomo.exe"
    } else {
        "mihomo"
    });
    std::fs::write(&bin_path, b"mihomo-binary-v1-bytes").unwrap();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let state_db_path = cfg_mgr.state_db_path();
    let runtime_dir = cfg_mgr.runtime_dir();
    let svc = ConfigurableService::new(false);
    let kernel = Arc::new(MockKernel::default());
    let backend = Arc::new(ConfigurableServiceBackend {
        svc: Arc::clone(&svc),
        kernel: Arc::clone(&kernel),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin_path.clone()),
            service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
            service_control_backend: Some(backend),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Install service with a user-writable binary; verify kv_meta service:receipt is persisted,
    //    schema stays at v1, and NO standalone service_receipt.json file is created.
    handle
        .bus()
        .service_action(ServiceControlAction::Install)
        .await
        .expect("service install succeeds");

    assert!(
        !runtime_dir.join("service_receipt.json").exists(),
        "must not create standalone runtime/service_receipt.json"
    );
    let store = StateStore::open(&state_db_path).unwrap();
    assert_eq!(
        store.schema_version().unwrap(),
        CURRENT_STATE_DB_SCHEMA_VERSION
    );
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);
    let (raw_receipt, _) = store
        .get_kv_meta(KV_META_SERVICE_RECEIPT_KEY)
        .unwrap()
        .expect("service:receipt must be stored in state.db kv_meta");
    let receipt_json: serde_json::Value = serde_json::from_str(&raw_receipt).unwrap();
    assert_eq!(
        receipt_json["service_version"],
        serde_json::Value::String(env!("CARGO_PKG_VERSION").to_owned())
    );
    assert!(receipt_json["kernel_sha256"].as_str().is_some());

    let snap = handle.snapshot();
    assert!(!snap.runtime.service_needs_repair);
    assert_eq!(snap.runtime.service_drift_reason, None);

    // 2. Overwrite the SAME mihomo path in place; even though HandshakeAck only exposes
    //    `pinned_sha256_count = 1` (no raw hashes), kv_meta `service:receipt` proactively detects
    //    `ServiceDriftReason::KernelDigestChanged` before kernel start!
    std::fs::write(&bin_path, b"mihomo-binary-v2-updated-bytes").unwrap();
    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();

    let snap = handle.snapshot();
    assert!(snap.runtime.service_needs_repair);
    assert_eq!(
        snap.runtime.service_drift_reason,
        Some(ServiceDriftReason::KernelDigestChanged)
    );
    assert_eq!(
        snap.runtime.active_fault(true).map(|f| f.code),
        Some(RuntimeFaultCode::ServiceNeedsRepair {
            kind: ServiceErrorKind::UntrustedBinary,
            drift_reason: Some(ServiceDriftReason::KernelDigestChanged),
        })
    );

    // 3. Re-installing repairs and updates the receipt digest.
    handle
        .bus()
        .service_action(ServiceControlAction::Install)
        .await
        .expect("service repair succeeds");
    let snap = handle.snapshot();
    assert!(!snap.runtime.service_needs_repair);
    assert_eq!(snap.runtime.service_drift_reason, None);

    // 4. Uninstalling clears kv_meta service:receipt.
    handle
        .bus()
        .service_action(ServiceControlAction::Uninstall)
        .await
        .expect("service uninstall succeeds");
    assert!(
        store
            .get_kv_meta(KV_META_SERVICE_RECEIPT_KEY)
            .unwrap()
            .is_none(),
        "uninstall must clear service:receipt from kv_meta"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn set_mihomo_binary_path_immediately_reprobes_and_classifies_all_five_drift_reasons() {
    let dir = tempfile::tempdir().unwrap();
    let trusted_dir = dir.path().join("trusted");
    let outside_dir = dir.path().join("outside");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let bin_name = if cfg!(windows) {
        "mihomo.exe"
    } else {
        "mihomo"
    };
    let trusted_bin = trusted_dir.join(bin_name);
    let outside_bin = outside_dir.join(bin_name);
    std::fs::write(&trusted_bin, b"trusted-mihomo-v1").unwrap();
    std::fs::write(&outside_bin, b"outside-mihomo-v1").unwrap();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let svc = ConfigurableService::new(true);
    let trusted_hash = verve_sync::sha256_hex(b"trusted-mihomo-v1");
    *svc.policy.lock().unwrap() = Some(RemoteServicePolicy {
        trusted_dirs: vec![trusted_dir.clone()],
        allow_sha256: vec![trusted_hash],
        pinned_sha256_count: 1,
        runtime_dir: None,
    });
    let kernel = Arc::new(MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(trusted_bin.clone()),
            service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();
    assert!(!handle.snapshot().runtime.service_needs_repair);
    assert_eq!(handle.snapshot().runtime.service_drift_reason, None);

    // 1. BinaryOutsideTrustedDirs — triggered automatically by set_mihomo_binary_path without CheckStatus!
    handle
        .bus()
        .set_mihomo_binary_path(Some(outside_bin.clone()))
        .await
        .unwrap();
    assert!(
        wait_until(|| {
            handle.snapshot().runtime.service_drift_reason
                == Some(ServiceDriftReason::BinaryOutsideTrustedDirs)
        })
        .await,
        "set_mihomo_binary_path must immediately re-probe and detect BinaryOutsideTrustedDirs, got {:?}",
        handle.snapshot().runtime.service_drift_reason
    );
    assert!(handle.snapshot().runtime.service_needs_repair);

    // 2. UnpinnedUserWritableBinary
    *svc.policy.lock().unwrap() = Some(RemoteServicePolicy {
        trusted_dirs: vec![trusted_dir.clone()],
        allow_sha256: Vec::new(),
        pinned_sha256_count: 0,
        runtime_dir: None,
    });
    handle
        .bus()
        .set_mihomo_binary_path(Some(trusted_bin.clone()))
        .await
        .unwrap();
    assert!(
        wait_until(|| {
            handle.snapshot().runtime.service_drift_reason
                == Some(ServiceDriftReason::UnpinnedUserWritableBinary)
        })
        .await,
        "expected UnpinnedUserWritableBinary, got {:?}",
        handle.snapshot().runtime.service_drift_reason
    );

    // 3. KernelDigestChanged
    *svc.policy.lock().unwrap() = Some(RemoteServicePolicy {
        trusted_dirs: vec![trusted_dir.clone()],
        allow_sha256: vec![
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
        ],
        pinned_sha256_count: 1,
        runtime_dir: None,
    });
    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();
    assert_eq!(
        handle.snapshot().runtime.service_drift_reason,
        Some(ServiceDriftReason::KernelDigestChanged)
    );

    // 4. VersionMismatch
    *svc.service_version.lock().unwrap() = "0.0.1".into();
    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();
    assert_eq!(
        handle.snapshot().runtime.service_drift_reason,
        Some(ServiceDriftReason::VersionMismatch)
    );

    // 5. OwnerSidMismatch
    *svc.forced_error.lock().unwrap() = Some(ServiceErrorKind::Unauthorized);
    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();
    assert_eq!(
        handle.snapshot().runtime.service_drift_reason,
        Some(ServiceDriftReason::OwnerSidMismatch)
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn tun_unavailable_typed_reasons_and_install_and_enable_tun_closure() {
    let dir = tempfile::tempdir().unwrap();
    let bin_path = dir.path().join(if cfg!(windows) {
        "mihomo.exe"
    } else {
        "mihomo"
    });
    std::fs::write(&bin_path, b"mihomo-test-binary").unwrap();

    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let runtime_dir = cfg_mgr.runtime_dir();
    let svc = ConfigurableService::new(false);
    let kernel = Arc::new(MockKernel::default());
    let backend = Arc::new(ConfigurableServiceBackend {
        svc: Arc::clone(&svc),
        kernel: Arc::clone(&kernel),
    });

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::clone(&kernel),
        CoordinatorConfig {
            kernel_binary_path: Some(bin_path),
            service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
            service_control_backend: Some(backend),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .import_local_profile(
            "p1",
            "P1",
            "mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n",
            None,
        )
        .await
        .unwrap();
    handle.bus().activate_profile("p1").await.unwrap();

    if verve_sys::PlatformCapabilities::current().requires_elevated_direct_tun()
        && !verve_sys::is_process_elevated()
    {
        // 1. Missing service returns typed TunUnavailableReason::ServiceNotInstalled.
        let err = handle
            .bus()
            .set_tun_enabled(true)
            .await
            .expect_err("missing service must reject TUN");
        assert!(
            matches!(
                err,
                CoreError::TunUnavailable(TunUnavailableReason::ServiceNotInstalled)
            ),
            "expected ServiceNotInstalled, got {err:?}"
        );

        // 2. Installed but drifted service returns typed TunUnavailableReason::ServiceNeedsRepair.
        svc.installed.store(true, Ordering::SeqCst);
        *svc.service_version.lock().unwrap() = "0.0.1".into();
        let err = handle
            .bus()
            .set_tun_enabled(true)
            .await
            .expect_err("drifted service must reject TUN");
        assert!(
            matches!(
                err,
                CoreError::TunUnavailable(TunUnavailableReason::ServiceNeedsRepair)
            ),
            "expected ServiceNeedsRepair, got {err:?}"
        );
        svc.installed.store(false, Ordering::SeqCst);
    }

    // 3. Cancelled UAC / install failure during InstallAndEnableTun rolls back cleanly.
    svc.fail_install.store(true, Ordering::SeqCst);
    let err = handle
        .bus()
        .service_action(ServiceControlAction::InstallAndEnableTun)
        .await
        .expect_err("cancelled UAC must fail InstallAndEnableTun");
    assert!(matches!(err, CoreError::Sys(_)), "got {err:?}");
    let snap = handle.snapshot();
    assert!(!snap.settings.local.service_mode_enabled);
    assert!(!snap.settings.syncable.tun_enabled);
    assert!(!snap.runtime.tun_enabled);

    // 4. Successful InstallAndEnableTun promotes Service Mode, enables TUN, compiles active.yaml,
    //    and brings up the service-supervised kernel in one shot!
    svc.fail_install.store(false, Ordering::SeqCst);
    let status = handle
        .bus()
        .service_action(ServiceControlAction::InstallAndEnableTun)
        .await
        .expect("InstallAndEnableTun must succeed");
    assert!(matches!(status, ServiceStatus::Available { .. }));
    let snap = handle.snapshot();
    assert!(snap.settings.local.service_mode_enabled);
    assert!(snap.settings.syncable.tun_enabled);
    assert!(snap.runtime.kernel_running);
    assert!(snap.runtime.tun_enabled);
    let active_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).unwrap();
    assert!(active_yaml.contains("tun:"));
    assert!(active_yaml.contains("enable: true"));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn portable_mode_missing_service_exposes_switch_to_direct_mode_recovery_action() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_mgr = ConfigManager::open(dir.path()).unwrap();
    let mut local = cfg_mgr.load_local().unwrap();
    local.service_mode_enabled = true;
    cfg_mgr.save_local(&local).unwrap();

    let svc = ConfigurableService::new(false);
    let kernel = Arc::new(MockKernel::default());

    let mut handle = AppCoordinator::spawn(
        cfg_mgr,
        CompilerPipeline::default(),
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(&svc) as Arc<dyn ServiceIpcClient>,
            "mihomo",
            "pipe",
        )),
        Arc::clone(&kernel),
        CoordinatorConfig {
            portable_mode: true,
            service_ipc_client: Some(Arc::clone(&svc) as Arc<dyn ServiceIpcClient>),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            ..Default::default()
        },
    )
    .unwrap();

    handle
        .bus()
        .service_action(ServiceControlAction::CheckStatus)
        .await
        .unwrap();

    let snap = handle.snapshot();
    assert!(snap.runtime.portable_mode);
    let fault = snap
        .runtime
        .active_fault(snap.settings.local.service_mode_enabled)
        .expect("missing service in Service Mode must surface active fault");
    assert_eq!(fault.primary_action, Some(RecoveryAction::RepairService));
    assert_eq!(
        fault.secondary_action,
        Some(RecoveryAction::SwitchToDirectMode),
        "portable mode without verve-service must offer SwitchToDirectMode"
    );

    // Switching back to Direct Mode persists service_mode_enabled = false and clears the fault.
    handle.bus().set_service_mode(false).await.unwrap();
    let snap = handle.snapshot();
    assert!(!snap.settings.local.service_mode_enabled);
    assert!(
        snap.runtime
            .active_fault(snap.settings.local.service_mode_enabled)
            .is_none(),
        "switching to Direct Mode must clear the service-unavailable fault"
    );

    handle.shutdown().await.unwrap();
}
