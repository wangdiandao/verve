//! Single-writer CQRS [`AppCoordinator`], [`MihomoCoordinatorBuilder`], and domain handlers.

mod apply;
mod builder;
mod client_import;
mod composition;
mod fragments;
mod mrs;
mod rule_files;
pub use fragments::FragmentPreview;
mod geodata;
pub use composition::CompositionPreview;
mod history;
mod hotkeys;
mod inbounds;
pub use inbounds::InboundReview;
mod disconnect;
mod lifecycle;
mod local_backup;
mod maintenance;
pub use local_backup::{LocalBackupAction, LocalBackupFailure, LocalBackupStatus};
mod network;
mod network_binding;
mod overrides;
pub use network_binding::NetworkBindingReview;
mod profiles;
mod usage;
pub use profiles::preview::{NamedChanges, SubscriptionChanges, SubscriptionPreview};
pub use usage::{UsageHistory, UsageScope};
mod proxies;
mod recovery;
mod restore;
pub use restore::{RestorePreview, RestoreSource};

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use verve_compiler::CompilerPipeline;
use verve_config::{
    ConfigManager, LocalMachineConfig, ProfileEntry, SchemaDomain, StateStore, SyncableConfig,
};
use verve_kernel::{
    KernelSupervisor, LogLevel, ProviderKind, ProxyKernel, ProxyMode, TelemetryKind,
};
use verve_sync::{BackupMeta, DynBackupBackend};
use verve_sys::{
    AutoLaunchBackend, AutoLaunchManager, GlobalHotkeyManager, OsEvent, OsEventBus,
    SystemProxyManager,
};

use crate::commands::{
    AppCommand, BatchRefreshResult, CommandBus, ProviderBatchUpdateReport, ServiceControlAction,
};
use crate::error::CoreError;
use crate::exit_ip::{ExitIpInfo, ExitIpLookup, ReqwestExitIpLookup};
use crate::geo::{GeoDataDownloader, GeoDataState};
use crate::service_ipc::{OsServiceControlBackend, ServiceControlBackend, ServiceErrorKind};
use crate::snapshot::{
    AppSnapshot, KernelRecoveryState, KernelTransitionState, ProfilesSlice, RuntimeSlice,
    ServiceBusyAction, ServiceStatus, SettingsSlice, SnapshotStore,
};
use crate::subscription::{ReqwestSubscriptionFetcher, SubscriptionFetcher};
use crate::telemetry::TelemetryHub;
use crate::updater::{
    GitHubUpdateChecker, ReqwestUpdateDownloader, UpdateCheckResult, UpdateChecker,
    UpdateDownloader, UpdateInstaller, UpdateRuntimeState, UpdateStage, WindowsNsisInstaller,
    is_newer_semver,
};

pub use builder::{
    BootServiceScmProbe, CoordinatorConfig, CoordinatorHandle, DEFAULT_SHUTDOWN_TIMEOUT,
    MihomoCoordinatorBuilder, resolve_default_mihomo_kernel,
};

use builder::{
    LoadedSettings, SharedSystemProxyBackend, default_system_proxy_backend,
    load_settings_for_startup,
};

const AUTO_UPDATE_TICK_SECS: u64 = 60;
/// Short startup delay before checking due remote profile updates once initial bootstrap settles.
const INITIAL_PROFILE_AUTO_UPDATE_DELAY: Duration = Duration::from_secs(3);
/// Short startup delay before checking due GeoData auto-updates once initial bootstrap settles.
const INITIAL_GEO_AUTO_UPDATE_DELAY: Duration = Duration::from_secs(3);
/// Safety cap before `initial_bootstrap_settled` force-settles so background checks are never
/// starved indefinitely if startup stalls.
const INITIAL_BOOTSTRAP_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Additional stagger applied to the startup automatic update check when launched at OS login
/// (`--autostart`) so release checks avoid cold-boot I/O and DHCP storms.
const AUTOSTART_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(15);
/// Trailing-edge debounce window for OS `WakeUp` / `NetworkChanged` bursts inside the coordinator.
const OS_TRANSITION_DEBOUNCE: Duration = Duration::from_millis(250);

/// Structured output of probing `verve-service` over Protocol v2.
#[derive(Debug, Clone)]
pub(super) struct ServiceProbeResult {
    pub(super) status: ServiceStatus,
    pub(super) service_version: Option<String>,
    pub(super) needs_repair: bool,
    pub(super) drift_reason: Option<crate::snapshot::ServiceDriftReason>,
    pub(super) error_kind: Option<ServiceErrorKind>,
    pub(super) supports_staging: bool,
    pub(super) last_exit_reason: Option<String>,
    pub(super) restart_count: u32,
}

impl ServiceProbeResult {
    pub(super) fn apply_to_runtime(&self, runtime: &mut RuntimeSlice) {
        runtime.service_status = self.status.clone();
        runtime.service_version = self.service_version.clone();
        runtime.service_needs_repair = self.needs_repair;
        runtime.service_drift_reason = self.drift_reason;
        runtime.service_error_kind = self.error_kind;
        runtime.service_supports_staging = self.supports_staging;
        runtime.set_service_last_exit_reason(self.last_exit_reason.clone());
        runtime.service_restart_count = self.restart_count;
    }
}

/// Internal completion messages sent from spawned async I/O tasks back to the single-writer loop.
pub(super) enum InternalEvent {
    NetworkObserved(u64, Option<String>, verve_sys::LocalNetworkId),
    Disconnected {
        successful: crate::ConnectionSelection,
        report: crate::DisconnectReport,
        reply: oneshot::Sender<Result<crate::DisconnectReport, CoreError>>,
    },
    ImportRemote {
        url: String,
        name: Option<String>,
        outcome: profiles::FetchOutcome,
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    RefreshProfile {
        trigger: profiles::RefreshTrigger,
        profile_id: String,
        generation: u64,
        requested_url: String,
        outcome: profiles::FetchOutcome,
        reply: Option<oneshot::Sender<Result<ProfileEntry, CoreError>>>,
    },
    BatchRefresh {
        results: Vec<(String, u64, String, profiles::FetchOutcome)>,
        reply: Option<oneshot::Sender<Result<BatchRefreshResult, CoreError>>>,
    },
    /// A latency test batch resolved its targets; they are now in flight.
    DelayStarted {
        batch: proxies::DelayBatchId,
        nodes: Vec<String>,
    },
    /// Latency results that arrived since the previous progress event of the batch.
    DelayProgress {
        batch: proxies::DelayBatchId,
        measured: Vec<(String, verve_kernel::ProxyDelayState)>,
    },
    DelayFinished(Box<proxies::DelayFinished>),
    RuleProviderBatchStarted {
        names: Vec<String>,
    },
    RuleProviderBatchProgress {
        name: String,
        error: Option<String>,
        completed: usize,
        total: usize,
    },
    ProviderOperationCompleted {
        kind: ProviderKind,
        action: &'static str,
        provider_name: Option<String>,
        result: Result<(), CoreError>,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    ProviderBatchOperationCompleted {
        kind: ProviderKind,
        result: Result<ProviderBatchUpdateReport, CoreError>,
        reply: Option<oneshot::Sender<Result<ProviderBatchUpdateReport, CoreError>>>,
    },
    ServiceProbe {
        epoch: u64,
        probe: ServiceProbeResult,
    },
    ServiceActionCompleted {
        epoch: u64,
        action: ServiceControlAction,
        result: Result<ServiceStatus, CoreError>,
        probe: Option<ServiceProbeResult>,
        /// Advisory installation receipt persisted to `state.db` `kv_meta` when install succeeds.
        installed_receipt: Option<network::ServiceReceipt>,
        /// `true` for install/repair/uninstall completions that end service maintenance.
        ends_maintenance: bool,
        reply: Option<oneshot::Sender<Result<ServiceStatus, CoreError>>>,
    },
    GeoDataPrepared {
        result: Result<usize, CoreError>,
    },
    GeoDataUpdated {
        automatic: bool,
        result: Result<crate::geo::GeoUpdateBatchOutcome, CoreError>,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    LocalBackupDone(Box<local_backup::Completed>),
    WebDavBackup {
        automatic: bool,
        outcome: Result<maintenance::WebDavBackupOutcome, CoreError>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    },
    BackupPreviewReady {
        result: Result<RestorePreview, CoreError>,
        reply: oneshot::Sender<Result<RestorePreview, CoreError>>,
    },
    UpdateChecked {
        automatic: bool,
        result: Result<UpdateCheckResult, CoreError>,
        reply: Option<oneshot::Sender<Result<UpdateCheckResult, CoreError>>>,
    },
    UpdateDownloaded {
        download_id: u64,
        cancelled: bool,
        result: Result<crate::InstallerReceipt, CoreError>,
        reply: Option<oneshot::Sender<Result<PathBuf, CoreError>>>,
    },
    InstallerVerified {
        id: u64,
        result: Result<std::fs::File, CoreError>,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    ExitIpLookupCompleted {
        epoch: u64,
        result: Result<ExitIpInfo, CoreError>,
    },
}

/// Single-writer CQRS orchestrator serializing configuration, compilation, and kernel control.
pub struct AppCoordinator<K: ProxyKernel> {
    pub(super) config_manager: ConfigManager,
    bindings: network_binding::Bindings,
    pub(super) state_store: StateStore,
    pub(super) syncable: SyncableConfig,
    pub(super) local: LocalMachineConfig,
    pub(super) compiler: Arc<CompilerPipeline>,
    pub(super) supervisor: KernelSupervisor,
    pub(super) kernel: Arc<K>,
    pub(super) snapshots: Arc<SnapshotStore>,
    usage: Option<usage::Recorder>,
    pub(super) telemetry: TelemetryHub<K>,
    pub(super) sysproxy_manager: SystemProxyManager<SharedSystemProxyBackend>,
    pub(super) sysproxy_applied: bool,
    pub(super) kernel_expected_running: bool,
    pub(super) watchdog_consecutive_ipc_failures: u32,
    pub(super) subscription_fetcher: Arc<dyn SubscriptionFetcher>,
    /// Last successful subscription download route per URL (session memory).
    pub(super) fetch_route_memory: profiles::RouteMemory,
    pub(super) auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    pub(super) has_custom_auto_launch_backend: bool,
    pub(super) service_control_backend: Arc<dyn ServiceControlBackend>,
    pub(super) backup_backend: Option<Arc<dyn DynBackupBackend>>,
    pub(super) update_checker: Arc<dyn UpdateChecker>,
    pub(super) update_downloader: Arc<dyn UpdateDownloader>,
    pub(super) update_installer: Arc<dyn UpdateInstaller>,
    pub(super) active_update_download: Option<(u64, CancellationToken)>,
    pub(super) installer_receipt: Option<crate::InstallerReceipt>,
    pub(super) next_update_download_id: u64,
    pub(super) exit_ip_lookup: Arc<dyn ExitIpLookup>,
    /// Single-flight waiters attached to the active on-demand egress IP lookup, if any.
    pub(super) exit_ip_in_flight: bool,
    pub(super) exit_ip_waiters: Vec<oneshot::Sender<Result<ExitIpInfo, CoreError>>>,
    /// Monotonic epoch incremented on routing changes so cached or in-flight exit IP results are
    /// accurately marked stale.
    pub(super) exit_ip_epoch: u64,
    pub(super) os_events: Option<OsEventBus>,
    pub(super) hotkey_manager: Option<GlobalHotkeyManager>,
    pub(super) webdav_sync_state: maintenance::WebDavSyncScheduleState,
    pub(super) last_log_cleanup_unix_secs: Option<i64>,
    pub(super) last_auto_update_check_unix_secs: Option<i64>,
    pub(super) last_sysproxy_guard_check: Instant,
    pub(super) last_runtime_readback: Instant,
    /// Non-blocking grace window while waiting for Mihomo/Wintun to bring up the TUN device
    /// after kernel start, clean restart, or an in-place TUN `PATCH /configs`.
    tun_start_verify: Option<lifecycle::TunStartVerifyState>,
    /// Non-blocking cold-boot retry state while waiting for `verve-service` to bind its Named Pipe.
    pub(super) boot_service_retry: Option<lifecycle::BootServiceRetryState>,
    /// Unified startup settlement gate (`false` -> `true` once boot/geo/service retries settle or
    /// after the 30 s safety fallback) for staggering startup background checks.
    pub(super) initial_bootstrap_settled_tx: watch::Sender<bool>,
    /// Safety fallback deadline ensuring `initial_bootstrap_settled` always resolves within 30 s.
    pub(super) bootstrap_settle_deadline: Option<tokio::time::Instant>,
    /// Scheduled instant for the staggered initial automatic release update check.
    pub(super) initial_update_check_due: Option<tokio::time::Instant>,
    /// Scheduled instant for the initial due remote profile refresh check after bootstrap settles.
    pub(super) initial_profile_update_due: Option<tokio::time::Instant>,
    /// Scheduled instant for the initial due GeoData update check after bootstrap settles.
    pub(super) initial_geo_update_due: Option<tokio::time::Instant>,
    /// Armed when an offline cold boot fails so the first `OsEvent::NetworkChanged` retries once.
    pub(super) pending_network_boot_retry: bool,
    /// Recent times the System Proxy Guard found the OS proxy changed away from Verve.
    pub(super) sysproxy_guard_tampers: VecDeque<Instant>,
    /// Whether the guard stopped re-applying because of repeated external changes.
    pub(super) sysproxy_guard_paused: bool,
    /// Unexpected kernel exits inside the crash window.
    pub(super) crash_tracker: recovery::CrashTracker,
    /// When the next automatic crash restart is due, if one is scheduled.
    pub(super) crash_restart_due: Option<tokio::time::Instant>,
    /// In-flight privileged service install/repair/uninstall.
    pub(super) service_maintenance: Option<recovery::ServiceMaintenance>,
    /// Monotonic epoch incremented on kernel/service lifecycle transitions so stale async
    /// `ServiceProbe` / `CheckStatus` completions never overwrite newer runtime state.
    pub(super) service_probe_epoch: u64,
    /// First-start geo database downloader (`None` disables the gate).
    pub(super) geo_downloader: Option<Arc<GeoDataDownloader>>,
    pub(super) geo_download_in_flight: bool,
    /// User-initiated starts waiting for the geo database download.
    pub(super) deferred_starts: Vec<recovery::DeferredStart>,
    /// Minimum severity currently requested by the kernel `/logs` telemetry stream.
    pub(super) log_stream_level: LogLevel,
    /// Latency test batches still in flight.
    pub(super) delay_tests: proxies::DelayTests,
    /// Session-local non-persisted latency failure states (`Timeout` / `Error`) with timestamps.
    session_delay_states: HashMap<String, (verve_kernel::ProxyDelayState, i64)>,
    /// Read-only `dialer-proxy` relay metadata extracted from the compiled `active.yaml`.
    compiled_dialer_proxies: apply::CompiledDialerProxyMap,
    rule_files: Vec<rule_files::RuleFile>,
    /// Remote profile IDs currently being refreshed mapped to their monotonic generation.
    pub(super) in_flight_profile_refreshes: BTreeMap<String, u64>,
    pub(super) next_profile_refresh_gen: u64,
    /// Single-flight guard for WebDAV backup uploads.
    local_backup: local_backup::Schedule,
    pub(super) webdav_backup_in_flight: bool,
    /// Single-flight guard for WebDAV snapshot restores.
    pub(super) webdav_restore_in_flight: bool,
    /// Single-flight guard for GitHub update checks.
    pub(super) update_check_in_flight: bool,
    /// Pending debounced OS wake/network transition `(reason, fire_at)`.
    pub(super) pending_os_transition: Option<(&'static str, tokio::time::Instant)>,
    /// Whether the OS recently signalled a suspend transition (`PBT_APMSUSPEND`).
    pub(super) system_suspended: bool,
    /// Last time wake/network recovery attempted a bounded TUN self-heal.
    pub(super) last_tun_wake_recovery: Option<Instant>,
    /// Last time a `network_changed` recovery ran, used to coalesce rapid back-to-back OS bursts.
    pub(super) last_network_change_recovery: Option<Instant>,
    /// Idempotent guard ensuring `handle_shutdown` / `handle_session_ending` run at most once.
    pub(super) shutdown_completed: bool,
    pub(super) internal_tx: mpsc::UnboundedSender<InternalEvent>,
    pub(super) shutdown_token: CancellationToken,
    pub(super) config: CoordinatorConfig,
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Initializes state from disk and spawns the single-writer coordinator loop on Tokio.
    pub fn spawn(
        config_manager: ConfigManager,
        compiler: CompilerPipeline,
        supervisor: KernelSupervisor,
        kernel: Arc<K>,
        config: CoordinatorConfig,
    ) -> Result<CoordinatorHandle<K>, CoreError> {
        let loaded = load_settings_for_startup(&config_manager)?;
        Self::spawn_with_loaded(config_manager, loaded, compiler, supervisor, kernel, config)
    }

    pub(super) fn spawn_with_loaded(
        config_manager: ConfigManager,
        loaded: LoadedSettings,
        compiler: CompilerPipeline,
        supervisor: KernelSupervisor,
        kernel: Arc<K>,
        config: CoordinatorConfig,
    ) -> Result<CoordinatorHandle<K>, CoreError> {
        let LoadedSettings {
            syncable,
            mut local,
            mut store_notices,
        } = loaded;
        clear_stale_skipped_update_version(&mut local, env!("CARGO_PKG_VERSION"), &config_manager);
        let (state_store, state_store_notice) = config_manager.open_state_store_or_recover()?;
        if let Some(notice) = state_store_notice {
            tracing::warn!(
                file = %notice.file,
                kind = ?notice.kind,
                "SQLite state store recovered at startup"
            );
            store_notices.push(notice);
        }
        let paused_subscription_ids = history::reconcile(&config_manager, &state_store, &syncable)?;
        if let Err(error) =
            inbounds::carry_forward_active_scope(&config_manager, &syncable, &state_store)
        {
            tracing::warn!(%error, "could not carry forward subscription inbound scope");
        }
        let sysproxy_backend = config
            .system_proxy_backend
            .clone()
            .unwrap_or_else(default_system_proxy_backend);
        let sysproxy_manager = SystemProxyManager::with_backend(
            config_manager.runtime_dir(),
            SharedSystemProxyBackend(sysproxy_backend),
        );

        let subscription_fetcher = config
            .subscription_fetcher
            .clone()
            .unwrap_or_else(|| Arc::new(ReqwestSubscriptionFetcher::default()));
        let auto_launch_backend = config.auto_launch_backend.clone();
        let has_custom_auto_launch_backend = auto_launch_backend.is_some();
        let service_control_backend = config
            .service_control_backend
            .clone()
            .unwrap_or_else(|| Arc::new(OsServiceControlBackend::default()));
        let backup_backend = config.backup_backend.clone();
        let update_checker = config
            .update_checker
            .clone()
            .unwrap_or_else(|| Arc::new(GitHubUpdateChecker::default()));
        let update_downloader = config
            .update_downloader
            .clone()
            .unwrap_or_else(|| Arc::new(ReqwestUpdateDownloader::default()));
        let update_installer = config
            .update_installer
            .clone()
            .unwrap_or_else(|| Arc::new(WindowsNsisInstaller));
        let exit_ip_lookup = config
            .exit_ip_lookup
            .clone()
            .unwrap_or_else(|| Arc::new(ReqwestExitIpLookup::default()));
        let os_events = config.os_events.clone();
        let geo_downloader = if config.geo_data_sources.is_empty() {
            None
        } else {
            match GeoDataDownloader::new(config.geo_data_sources.clone()) {
                Ok(downloader) => Some(Arc::new(downloader)),
                Err(err) => {
                    tracing::warn!(error = %err, "geo data downloader unavailable");
                    None
                }
            }
        };

        if syncable.external_controller.enabled && !syncable.external_controller.secret.is_empty() {
            kernel.set_secret(Some(syncable.external_controller.secret.clone()));
        }
        let log_stream_level = parse_log_level(&syncable.log_level);
        kernel.set_log_level(log_stream_level);

        // Heal stale crash marker left by a previous unclean exit without erasing the user's
        // persisted desired `syncable.system_proxy_enabled` intent.
        match sysproxy_manager.heal_if_crashed() {
            Ok(true) => {
                tracing::warn!(
                    "healed stale system proxy takeover marker from previous unclean exit"
                );
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to heal stale system proxy marker on startup");
            }
        }

        let usages_vec = state_store.list_profile_usages()?;
        let usages: BTreeMap<String, _> = usages_vec
            .into_iter()
            .map(|usage| (usage.profile_id.clone(), usage))
            .collect();

        let active_profile_name = syncable.active_profile_id.as_deref().and_then(|active_id| {
            syncable
                .profiles
                .iter()
                .find(|entry| entry.id == active_id)
                .map(|entry| entry.name.clone())
        });
        let active_profile_has_dns_policy =
            overrides::detect_active_profile_dns_policy(&config_manager, &syncable);

        let initial_running = supervisor.is_running();
        let initial_kernel_binary = lifecycle::resolve_kernel_binary_resolution_for(
            &local,
            config.kernel_binary_path.as_deref(),
        );
        let webdav_sync_state = maintenance::load_webdav_sync_state(&state_store);
        let initial_webdav_sync_status = webdav_sync_state.to_runtime_status(
            &local.webdav,
            config
                .webdav_failure_backoff_base_override
                .unwrap_or(maintenance::WEBDAV_FAILURE_BACKOFF_BASE_SECS),
        );
        let initial_undo_restore_snapshot =
            verve_sync::list_local_safety_snapshots(&config_manager)
                .ok()
                .and_then(|snaps| {
                    snaps
                        .into_iter()
                        .find(|s| s.kind == verve_sync::LocalSafetySnapshotKind::PreRestore)
                });
        let initial_geo_state = {
            let pending = crate::geo::count_pending_geo_files(&config_manager.runtime_dir());
            if pending > 0 {
                GeoDataState::PendingRestart {
                    pending_count: u32::try_from(pending).unwrap_or(u32::MAX),
                }
            } else {
                GeoDataState::Idle
            }
        };

        let (compiled_dialer_proxies, compiled_rules, rule_files) = config_manager
            .read_active_yaml()
            .ok()
            .flatten()
            .map(|yaml| {
                apply::compiled_metadata(
                    &config_manager.runtime_dir(),
                    &yaml,
                    syncable.active_profile_id.as_deref(),
                )
            })
            .unwrap_or_default();
        let initial_snapshot = AppSnapshot {
            runtime: Arc::new(RuntimeSlice {
                revision: 0,
                proxy_mode: parse_proxy_mode(&syncable.proxy_mode),
                kernel_generation: 0,
                kernel_running: initial_running,
                kernel_transition: KernelTransitionState::Idle,
                kernel_pid: supervisor.pid(),
                kernel_version: None,
                kernel_started_at_unix_secs: None,
                active_profile_id: syncable.active_profile_id.clone(),
                active_profile_name,
                active_profile_has_dns_policy,
                mixed_port: syncable.mixed_port,
                system_proxy_enabled: false,
                tun_enabled: initial_running && syncable.tun_enabled,
                tun_verifying: false,
                sysproxy_bypass_dropped: network::dropped_custom_bypass(&syncable),
                control_endpoint: Some(config.control_endpoint.clone()),
                service_status: ServiceStatus::Unknown,
                service_busy: None,
                service_version: None,
                service_needs_repair: false,
                service_drift_reason: None,
                portable_mode: config.portable_mode,
                service_error_kind: None,
                service_supports_staging: false,
                service_last_exit_reason: None,
                service_last_exit: None,
                service_restart_count: 0,
                kernel_binary: initial_kernel_binary,
                update: UpdateRuntimeState::default(),
                kernel_recovery: KernelRecoveryState::Idle,
                sysproxy_guard_paused: false,
                geo_data: initial_geo_state,
                webdav_backing_up: false,
                webdav_sync_status: initial_webdav_sync_status,
                latest_undo_restore_snapshot: initial_undo_restore_snapshot,
                exit_ip: None,
                exit_ip_loading: false,
                exit_ip_error: None,
                running_previous_revision: None,
                kernel_fault: None,
                tun_fault: None,
                sysproxy_fault: None,
                last_error: None,
                last_fault: None,
            }),
            profiles: Arc::new(ProfilesSlice {
                revision: 0,
                profiles: syncable.profiles.clone(),
                usages,
                active_profile_id: syncable.active_profile_id.clone(),
                paused_subscription_ids,
                refreshing_profile_ids: std::collections::BTreeSet::new(),
                refresh_failures: std::collections::BTreeMap::new(),
                last_fetch_diagnostics: std::collections::BTreeMap::new(),
                global_merge_enabled: syncable.global_merge_enabled,
                global_script_enabled: syncable.global_script_enabled,
                compiled_rules,
                quick_rules: syncable.effective_quick_rules(None),
                last_compile_diagnostic: None,
                last_compile_diagnostics: Vec::new(),
                last_compile_skipped: Vec::new(),
                last_compile_logs: Vec::new(),
                ignored_changes: Vec::new(),
            }),
            settings: Arc::new(SettingsSlice {
                revision: 0,
                syncable: syncable.clone(),
                local: local.clone(),
                store_notices,
                hotkey_registration_errors: Vec::new(),
            }),
            ..Default::default()
        };

        let snapshots = Arc::new(SnapshotStore::new(initial_snapshot));
        let telemetry = TelemetryHub::with_all_capacities(
            Arc::clone(&kernel),
            Arc::clone(&snapshots),
            config.traffic_history_capacity,
            config.log_capacity,
            config.closed_connections_capacity,
        );

        let (tx, rx) = mpsc::channel(config.command_buffer_capacity.max(1));
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        let (initial_bootstrap_settled_tx, initial_bootstrap_settled_rx) = watch::channel(false);
        let bus = CommandBus::new(tx);

        let shutdown_token = CancellationToken::new();
        let delay_tests = proxies::DelayTests::new(shutdown_token.clone());

        let mut coordinator = Self {
            local_backup: local_backup::Schedule::load(&state_store),
            bindings: network_binding::Bindings::load(&state_store, &syncable),
            config_manager,
            state_store,
            syncable,
            local,
            compiler: Arc::new(compiler),
            supervisor,
            kernel: Arc::clone(&kernel),
            snapshots: Arc::clone(&snapshots),
            usage: None,
            telemetry: telemetry.clone(),
            sysproxy_manager,
            sysproxy_applied: false,
            kernel_expected_running: initial_running,
            watchdog_consecutive_ipc_failures: 0,
            subscription_fetcher,
            fetch_route_memory: profiles::RouteMemory::default(),
            auto_launch_backend,
            has_custom_auto_launch_backend,
            service_control_backend,
            backup_backend,
            update_checker,
            update_downloader,
            update_installer,
            active_update_download: None,
            installer_receipt: None,
            next_update_download_id: 1,
            exit_ip_lookup,
            exit_ip_in_flight: false,
            exit_ip_waiters: Vec::new(),
            exit_ip_epoch: 0,
            os_events,
            hotkey_manager: None,
            webdav_sync_state,
            last_log_cleanup_unix_secs: None,
            last_auto_update_check_unix_secs: None,
            last_sysproxy_guard_check: Instant::now(),
            last_runtime_readback: Instant::now(),
            tun_start_verify: None,
            boot_service_retry: None,
            initial_bootstrap_settled_tx,
            bootstrap_settle_deadline: None,
            initial_update_check_due: None,
            initial_profile_update_due: None,
            initial_geo_update_due: None,
            pending_network_boot_retry: false,
            sysproxy_guard_tampers: VecDeque::new(),
            sysproxy_guard_paused: false,
            crash_tracker: recovery::CrashTracker::default(),
            crash_restart_due: None,
            service_maintenance: None,
            service_probe_epoch: 0,
            geo_downloader,
            geo_download_in_flight: false,
            deferred_starts: Vec::new(),
            log_stream_level,
            delay_tests,
            session_delay_states: HashMap::new(),
            compiled_dialer_proxies,
            rule_files,
            in_flight_profile_refreshes: BTreeMap::new(),
            next_profile_refresh_gen: 1,
            webdav_backup_in_flight: false,
            webdav_restore_in_flight: false,
            update_check_in_flight: false,
            pending_os_transition: None,
            system_suspended: false,
            last_tun_wake_recovery: None,
            last_network_change_recovery: None,
            shutdown_completed: false,
            internal_tx,
            shutdown_token,
            config,
        };

        if coordinator.syncable.hotkeys.enabled {
            match coordinator.sync_hotkeys_with_os() {
                Ok(report) if !report.is_ok() => {
                    tracing::warn!(
                        errors = ?report.errors,
                        "some startup global hotkeys could not be registered"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "startup global hotkey initialization failed");
                }
            }
        }

        let task = tokio::spawn(coordinator.run_loop(rx, internal_rx));

        Ok(CoordinatorHandle::new(
            bus,
            snapshots,
            telemetry,
            kernel,
            initial_bootstrap_settled_rx,
            task,
        ))
    }

    async fn run_loop(
        mut self,
        mut rx: mpsc::Receiver<AppCommand>,
        mut internal_rx: mpsc::UnboundedReceiver<InternalEvent>,
    ) {
        if self.syncable.log_retention_days > 0 {
            self.last_log_cleanup_unix_secs = Some(now_unix_secs());
            let manager = self.config_manager.clone();
            let days = self.syncable.log_retention_days;
            tokio::task::spawn_blocking(move || {
                if let Err(err) = manager.cleanup_expired_logs(days) {
                    tracing::warn!(error = %err, "background startup expired log cleanup failed");
                }
            });
        }

        // Reconcile the OS login auto-launch target path on boot without overriding a user's
        // manual disable in Windows Task Manager (`StartupApproved\Run`).
        if !self.has_custom_auto_launch_backend {
            let desired_auto_launch = self.local.auto_launch;
            let silent_start = self.local.silent_start;
            tokio::task::spawn_blocking(move || {
                match builder::default_auto_launch_backend(silent_start) {
                    Ok(backend) => {
                        let manager =
                            AutoLaunchManager::new(builder::SharedAutoLaunchBackend(backend));
                        if let Err(err) = manager.reconcile(desired_auto_launch) {
                            tracing::warn!(
                                error = %err,
                                "background startup auto-launch reconciliation failed"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to initialize auto-launch backend for startup reconciliation"
                        );
                    }
                }
            });
        }

        self.seed_bundled_geo_files(&crate::geo::ALL_GEO_FILES)
            .await;

        self.cleanup_stale_update_installers();

        if self.config.auto_start_on_boot {
            self.bootstrap_settle_deadline =
                Some(tokio::time::Instant::now() + self.bootstrap_settle_timeout());
            self.start_with_geo_gate(recovery::DeferredStart::Bootstrap(None))
                .await;
            if !self.geo_download_in_flight && self.boot_service_retry.is_none() {
                self.mark_initial_bootstrap_settled("bootstrap_completed");
            }
        } else {
            self.mark_initial_bootstrap_settled("no_auto_start");
        }

        self.resume_usage().await;
        self.schedule_local_backup();
        let mut os_rx = self.os_events.as_ref().map(OsEventBus::subscribe);
        self.observe_network();
        let mut suspend_rx = self.os_events.as_ref().map(OsEventBus::subscribe_suspend);
        let auto_update_interval = self
            .config
            .auto_update_tick_interval_override
            .unwrap_or(Duration::from_secs(AUTO_UPDATE_TICK_SECS))
            .max(Duration::from_millis(10));
        let mut auto_update_tick = tokio::time::interval(auto_update_interval);
        auto_update_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        auto_update_tick.tick().await;

        let watchdog_interval = self
            .config
            .kernel_watchdog_interval
            .max(Duration::from_millis(25));
        let mut watchdog_tick = tokio::time::interval(watchdog_interval);
        watchdog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        watchdog_tick.tick().await;

        loop {
            self.observe_backup_edits();
            tokio::select! {
                maybe_cmd = rx.recv() => {
                    let Some(command) = maybe_cmd else {
                        break;
                    };
                    if self.dispatch_command(command).await {
                        return;
                    }
                    self.sync_log_stream_level();
                }
                maybe_event = internal_rx.recv() => {
                    if let Some(event) = maybe_event {
                        self.handle_internal_event(event).await;
                        self.sync_log_stream_level();
                    }
                }
                os_event = recv_optional_os_event(&mut os_rx), if os_rx.is_some() => {
                    match os_event {
                        Ok(OsEvent::HotkeyTriggered(action)) => {
                            self.handle_hotkey_triggered(action).await;
                        }
                        Ok(OsEvent::WakeUp) => {
                            self.queue_os_transition("wake_up");
                        }
                        Ok(OsEvent::NetworkChanged) => {
                            self.queue_os_transition("network_changed");
                        }
                        Ok(OsEvent::SessionEnding) => {
                            tracing::info!("received OsEvent::SessionEnding; running urgent cleanup");
                            let _ = self.handle_session_ending().await;
                            return;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "coordinator os_events subscriber lagged");
                            self.queue_os_transition("network_changed");
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            os_rx = None;
                        }
                    }
                }
                suspend_evt = recv_optional_suspend(&mut suspend_rx), if suspend_rx.is_some() => {
                    match suspend_evt {
                        Ok(()) => {
                            tracing::info!("received OS suspend signal; deferring network transitions until wake");
                            self.system_suspended = true;
                            self.bindings.invalidate();
                            self.pending_os_transition = None;
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            self.system_suspended = true;
                            self.bindings.invalidate();
                            self.pending_os_transition = None;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            suspend_rx = None;
                        }
                    }
                }
                () = sleep_until_optional(self.pending_os_transition.map(|(_, at)| at)), if self.pending_os_transition.is_some() => {
                    if let Some((reason, _)) = self.pending_os_transition.take() {
                        self.handle_os_wake_or_network_change(reason).await;
                        self.observe_network();
                    }
                }
                () = sleep_until_optional(self.boot_service_retry_next_attempt()), if self.boot_service_retry.is_some() => {
                    self.poll_boot_service_retry().await;
                    self.sync_log_stream_level();
                }
                () = sleep_until_optional(self.bootstrap_settle_deadline), if self.bootstrap_settle_deadline.is_some() => {
                    self.mark_initial_bootstrap_settled("timeout_fallback");
                }
                () = sleep_until_optional(self.initial_update_check_due), if self.initial_update_check_due.is_some() => {
                    self.initial_update_check_due = None;
                    self.schedule_due_update_check();
                }
                () = sleep_until_optional(self.initial_profile_update_due), if self.initial_profile_update_due.is_some() => {
                    self.initial_profile_update_due = None;
                    self.schedule_due_profile_updates();
                }
                () = sleep_until_optional(self.initial_geo_update_due), if self.initial_geo_update_due.is_some() => {
                    self.initial_geo_update_due = None;
                    self.schedule_due_geo_update();
                }
                () = sleep_until_optional(self.crash_restart_due), if self.crash_restart_due.is_some() => {
                    self.run_scheduled_crash_restart().await;
                    self.sync_log_stream_level();
                }
                () = sleep_until_optional(self.tun_start_verify_next_poll()), if self.tun_start_verify.is_some() => {
                    self.poll_tun_start_verify().await;
                }
                _ = watchdog_tick.tick() => {
                    self.check_kernel_liveness().await;
                    self.reconcile_runtime_state_if_due().await;
                }
                _ = auto_update_tick.tick() => {
                    self.schedule_due_profile_updates();
                    self.schedule_due_geo_update();
                    self.check_due_log_cleanup();
                    self.schedule_due_webdav_sync();
                    self.schedule_local_backup();
                    self.schedule_due_update_check();
                }
            }
        }

        let _ = self.handle_shutdown().await;
    }

    /// Returns a watch receiver notified when initial bootstrap settles (or hits the 30 s cap).
    #[allow(dead_code)]
    pub(super) fn subscribe_initial_bootstrap_settled(&self) -> watch::Receiver<bool> {
        self.initial_bootstrap_settled_tx.subscribe()
    }

    /// Returns `true` once initial bootstrap has settled.
    pub(super) fn is_initial_bootstrap_settled(&self) -> bool {
        *self.initial_bootstrap_settled_tx.borrow()
    }

    fn bootstrap_settle_timeout(&self) -> Duration {
        self.config
            .bootstrap_settle_timeout_override
            .unwrap_or(INITIAL_BOOTSTRAP_SETTLE_TIMEOUT)
    }

    fn autostart_update_check_delay(&self) -> Duration {
        if self.config.launched_at_login {
            self.config
                .autostart_update_check_delay_override
                .unwrap_or(AUTOSTART_UPDATE_CHECK_DELAY)
        } else {
            Duration::ZERO
        }
    }

    /// Marks the initial bootstrap phase settled (idempotent) and arms staggered startup
    /// background checks (release update check and initial due profile refresh).
    pub(super) fn mark_initial_bootstrap_settled(&mut self, reason: &'static str) {
        self.bootstrap_settle_deadline = None;
        let transitioned = self
            .initial_bootstrap_settled_tx
            .send_if_modified(|settled| {
                if *settled {
                    false
                } else {
                    *settled = true;
                    true
                }
            });
        if !transitioned {
            return;
        }
        tracing::debug!(reason, "initial bootstrap settled");

        let now = tokio::time::Instant::now();
        let profile_update_delay = self
            .config
            .initial_profile_update_delay_override
            .unwrap_or(INITIAL_PROFILE_AUTO_UPDATE_DELAY);
        self.initial_profile_update_due = Some(now + profile_update_delay);
        let geo_delay = self
            .config
            .initial_geo_update_delay_override
            .unwrap_or(INITIAL_GEO_AUTO_UPDATE_DELAY);
        self.initial_geo_update_due = Some(now + geo_delay);

        let update_delay = self.autostart_update_check_delay();
        if update_delay.is_zero() {
            self.schedule_due_update_check();
        } else {
            tracing::debug!(
                delay_ms = u64::try_from(update_delay.as_millis()).unwrap_or(u64::MAX),
                "staggering startup automatic update check after login auto-launch"
            );
            self.initial_update_check_due = Some(now + update_delay);
        }
    }

    fn queue_os_transition(&mut self, reason: &'static str) {
        self.bindings.invalidate();
        if reason == "wake_up" {
            self.system_suspended = false;
        }
        let merged_reason = match self.pending_os_transition {
            Some(("wake_up", _)) => "wake_up",
            _ => reason,
        };
        self.pending_os_transition = Some((
            merged_reason,
            tokio::time::Instant::now() + OS_TRANSITION_DEBOUNCE,
        ));
    }

    /// Reconciles the kernel `/logs` stream severity with `syncable.log_level`, reopening a leased
    /// log stream when it changes (settings edit, WebDAV restore, ...) so the live log view
    /// follows the configured level instead of subscribing at `debug` verbosity.
    fn sync_log_stream_level(&mut self) {
        let level = parse_log_level(&self.syncable.log_level);
        if level == self.log_stream_level {
            return;
        }
        self.log_stream_level = level;
        self.kernel.set_log_level(level);
        self.telemetry.reconnect(TelemetryKind::Logs);
    }

    async fn handle_internal_event(&mut self, event: InternalEvent) {
        match event {
            InternalEvent::NetworkObserved(epoch, active, id) => {
                self.apply_network(epoch, active, id).await
            }
            InternalEvent::Disconnected {
                successful,
                report,
                reply,
            } => {
                disconnect::reconcile(&self.snapshots, successful);
                send_reply("disconnect_selection", Some(reply), Ok(report));
            }
            InternalEvent::ImportRemote {
                url,
                name,
                outcome,
                reply,
            } => {
                let res = self.commit_imported_remote_profile(url, name, outcome);
                send_reply("import_remote_profile", reply, res);
            }
            InternalEvent::RefreshProfile {
                trigger,
                profile_id,
                generation,
                requested_url,
                outcome,
                reply,
            } => {
                let res = self
                    .commit_refreshed_profile(
                        &profile_id,
                        generation,
                        &requested_url,
                        outcome,
                        trigger,
                    )
                    .await;
                send_reply("refresh_profile", reply, res);
            }
            InternalEvent::BatchRefresh { results, reply } => {
                let res = self.commit_batch_refreshed_profiles(results).await;
                send_reply("refresh_all_profiles", reply, Ok(res));
            }
            InternalEvent::DelayStarted { batch, nodes } => {
                self.start_delay_batch(batch, nodes);
            }
            InternalEvent::DelayProgress { batch, measured } => {
                self.apply_delay_results(batch, measured);
            }
            InternalEvent::DelayFinished(finished) => {
                self.finish_delay_batch(*finished);
            }
            InternalEvent::RuleProviderBatchStarted { names } => {
                self.apply_rule_provider_batch_started(names);
            }
            InternalEvent::RuleProviderBatchProgress {
                name,
                error,
                completed,
                total,
            } => {
                self.apply_rule_provider_batch_progress(name, error, completed, total);
            }
            InternalEvent::ProviderOperationCompleted {
                kind,
                action,
                provider_name,
                result,
                reply,
            } => {
                let final_res = self
                    .finish_provider_operation(kind, action, provider_name, result)
                    .await;
                send_reply(action, reply, final_res);
            }
            InternalEvent::ProviderBatchOperationCompleted {
                kind,
                result,
                reply,
            } => {
                let final_res = self.finish_provider_batch_operation(kind, result).await;
                send_reply("update_all_providers", reply, final_res);
            }
            InternalEvent::ServiceProbe { epoch, probe } => {
                if epoch != self.service_probe_epoch {
                    tracing::debug!(
                        epoch,
                        current_epoch = self.service_probe_epoch,
                        "dropping stale ServiceProbe result"
                    );
                    return;
                }
                let live_service_pid = if self.kernel_expected_running
                    && matches!(self.supervisor, KernelSupervisor::Service(_))
                {
                    self.supervisor.pid()
                } else {
                    None
                };
                self.snapshots.publish_runtime(|runtime| {
                    probe.apply_to_runtime(runtime);
                    if let Some(pid) = live_service_pid
                        && matches!(
                            runtime.service_status,
                            ServiceStatus::Available { running_pid: None }
                        )
                    {
                        runtime.service_status = ServiceStatus::Available {
                            running_pid: Some(pid),
                        };
                        runtime.set_service_last_exit_reason(None);
                    }
                });
            }
            InternalEvent::ServiceActionCompleted {
                epoch,
                action,
                result,
                probe,
                installed_receipt,
                ends_maintenance,
                reply,
            } => {
                let service_healthy = matches!(result, Ok(ServiceStatus::Available { .. }))
                    && probe.as_ref().is_none_or(|p| !p.needs_repair);
                let probe_is_fresh = epoch == self.service_probe_epoch;
                self.snapshots.publish_runtime(|runtime| {
                    if ends_maintenance || runtime.service_busy == Some(ServiceBusyAction::Checking)
                    {
                        runtime.service_busy = None;
                    }
                    if let Some(ref probe) = probe {
                        if probe_is_fresh {
                            probe.apply_to_runtime(runtime);
                        } else {
                            tracing::debug!(
                                epoch,
                                current_epoch = self.service_probe_epoch,
                                ends_maintenance,
                                "skipping stale service action probe snapshot update"
                            );
                        }
                    }
                    if let Err(ref err) = result {
                        runtime.set_core_error(err);
                    } else if ends_maintenance && service_healthy {
                        // Clear stale service/startup errors once install/repair brings the service
                        // back online cleanly; any subsequent kernel start error will re-populate it.
                        runtime.clear_kernel_fault();
                    }
                });

                if matches!(
                    action,
                    ServiceControlAction::Install | ServiceControlAction::InstallAndEnableTun
                ) && service_healthy
                    && let Some(mut receipt) = installed_receipt
                {
                    if let Some(ver) = probe
                        .as_ref()
                        .and_then(|p| p.service_version.as_deref())
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        receipt.service_version = ver.to_owned();
                    }
                    self.save_service_receipt(&receipt);
                }

                // Defer disabling `service_mode_enabled` and switching back to Direct supervision
                // until OS service uninstallation actually succeeds, so cancelling UAC or a failed
                // uninstall preserves the user's existing Service Mode configuration.
                if matches!(action, ServiceControlAction::Uninstall) && result.is_ok() {
                    self.clear_service_receipt();
                    if self.local.service_mode_enabled {
                        self.local.service_mode_enabled = false;
                        if let Err(err) = self.config_manager.save_local(&self.local) {
                            tracing::warn!(
                                error = %err,
                                "failed to persist service_mode_enabled = false after uninstall"
                            );
                        }
                        self.snapshots.publish_settings(|settings| {
                            settings.local = self.local.clone();
                        });
                    }
                    self.sync_supervisor_kind(false);
                }

                let maintenance_res = if ends_maintenance {
                    self.finish_service_maintenance(service_healthy).await
                } else {
                    Ok(())
                };
                let final_result = match (result, maintenance_res) {
                    (Ok(status), Ok(())) => Ok(status),
                    (Ok(_), Err(err)) => Err(err),
                    (Err(err), _) => Err(err),
                };
                send_reply("service_action", reply, final_result);
            }
            InternalEvent::GeoDataPrepared { result } => {
                self.finish_geo_download(result).await;
            }
            InternalEvent::GeoDataUpdated {
                automatic,
                result,
                reply,
            } => {
                self.finish_unified_geo_update(automatic, result, reply)
                    .await;
            }
            InternalEvent::LocalBackupDone(done) => self.finish_local_backup(*done).await,
            InternalEvent::WebDavBackup {
                automatic,
                outcome,
                reply,
            } => {
                self.finish_webdav_backup(automatic, outcome, reply);
            }
            InternalEvent::BackupPreviewReady { result, reply } => {
                self.webdav_restore_in_flight = false;
                send_reply("preview_backup_restore", Some(reply), result);
            }
            InternalEvent::UpdateChecked {
                automatic,
                result,
                reply,
            } => {
                self.update_check_in_flight = false;
                let checked_at = now_unix_secs();
                match &result {
                    Ok(checked) => {
                        self.snapshots.publish_runtime(|runtime| {
                            runtime.update.last_checked_unix_secs = Some(checked_at);
                            // The selected asset and its metadata must describe the same installer.
                            if !runtime.update.stage.is_busy() {
                                runtime.update.stage = if checked.has_update {
                                    UpdateStage::Available
                                } else {
                                    UpdateStage::UpToDate
                                };
                                runtime.update.latest = Some(checked.clone());
                                runtime.update.triggered_automatically = automatic;
                            }
                        });
                        if !checked.has_update
                            && clear_stale_skipped_update_version(
                                &mut self.local,
                                &checked.current_version,
                                &self.config_manager,
                            )
                        {
                            self.snapshots.publish_settings(|settings| {
                                settings.local = self.local.clone();
                            });
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        self.snapshots.publish_runtime(|runtime| {
                            runtime.update.last_checked_unix_secs = Some(checked_at);
                            if runtime.update.stage.is_busy() {
                                return;
                            }
                            if !automatic {
                                runtime.update.stage = UpdateStage::Failed { message: msg };
                            } else if matches!(runtime.update.stage, UpdateStage::Checking) {
                                runtime.update.stage = UpdateStage::Idle;
                            }
                            runtime.update.triggered_automatically = automatic;
                        });
                    }
                }
                send_reply("check_for_updates", reply, result);
            }
            InternalEvent::UpdateDownloaded {
                download_id,
                cancelled,
                result,
                reply,
            } => {
                let is_current = self
                    .active_update_download
                    .as_ref()
                    .is_some_and(|(active_id, _)| *active_id == download_id);
                if is_current {
                    self.active_update_download = None;
                    match &result {
                        Ok(receipt) => {
                            self.installer_receipt = Some(receipt.clone());
                            let installer_path = receipt.path.clone();
                            self.snapshots.publish_runtime(|runtime| {
                                runtime.update.stage =
                                    UpdateStage::ReadyToInstall { installer_path };
                            });
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            self.snapshots.publish_runtime(|runtime| {
                                if cancelled {
                                    runtime.update.stage = if runtime
                                        .update
                                        .latest
                                        .as_ref()
                                        .is_some_and(|r| r.has_update)
                                    {
                                        UpdateStage::Available
                                    } else {
                                        UpdateStage::Idle
                                    };
                                } else {
                                    runtime.update.stage = UpdateStage::Failed { message: msg };
                                }
                            });
                        }
                    }
                }
                send_reply("download_update", reply, result.map(|receipt| receipt.path));
            }
            InternalEvent::InstallerVerified { id, result, reply } => {
                let result = self.finish_install_verification(id, result).await;
                send_reply("install_update", reply, result);
            }
            InternalEvent::ExitIpLookupCompleted { epoch, result } => {
                self.finish_lookup_exit_ip(epoch, result);
            }
        }
    }

    async fn dispatch_command(&mut self, command: AppCommand) -> bool {
        match command {
            AppCommand::Profile(cmd) => self.dispatch_profile_command(cmd).await,
            AppCommand::Kernel(cmd) => self.dispatch_kernel_command(cmd).await,
            AppCommand::Proxy(cmd) => self.dispatch_proxy_command(cmd).await,
            AppCommand::Activity(cmd) => self.dispatch_activity_command(cmd).await,
            AppCommand::Settings(cmd) => self.dispatch_settings_command(cmd).await,
            AppCommand::Maintenance(cmd) => return self.dispatch_maintenance_command(cmd).await,
        }
        false
    }
}

pub(super) fn parse_proxy_mode(raw: &str) -> ProxyMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "global" => ProxyMode::Global,
        "direct" => ProxyMode::Direct,
        _ => ProxyMode::Rule,
    }
}

pub(super) fn proxy_mode_to_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

pub(super) fn parse_log_level(raw: &str) -> LogLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "debug" => LogLevel::Debug,
        "warning" | "warn" => LogLevel::Warning,
        "error" => LogLevel::Error,
        "silent" => LogLevel::Silent,
        _ => LogLevel::Info,
    }
}

pub(super) fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

pub(super) fn send_reply<T>(
    action: &'static str,
    reply: Option<oneshot::Sender<Result<T, CoreError>>>,
    res: Result<T, CoreError>,
) {
    match reply {
        Some(tx) => {
            let _ = tx.send(res);
        }
        None => {
            if let Err(err) = res {
                tracing::warn!(action, error = %err, "fire-and-forget coordinator command failed");
            }
        }
    }
}

async fn sleep_until_optional(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn recv_optional_os_event(
    rx: &mut Option<broadcast::Receiver<OsEvent>>,
) -> Result<OsEvent, broadcast::error::RecvError> {
    match rx {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn recv_optional_suspend(
    rx: &mut Option<broadcast::Receiver<()>>,
) -> Result<(), broadcast::error::RecvError> {
    match rx {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// Clears `local.skipped_update_version` whenever it is no longer strictly newer than
/// `current_version` (e.g. after upgrading past a previously skipped release) and persists the
/// cleanup unless `local.toml` was opened read-only.
fn clear_stale_skipped_update_version(
    local: &mut LocalMachineConfig,
    current_version: &str,
    config_manager: &ConfigManager,
) -> bool {
    let Some(skipped) = local.skipped_update_version.as_deref() else {
        return false;
    };
    if is_newer_semver(current_version, skipped) {
        return false;
    }
    let cleared = local.skipped_update_version.take();
    if !config_manager.is_read_only(SchemaDomain::Local)
        && let Err(err) = config_manager.save_local(local)
    {
        tracing::warn!(
            skipped = ?cleared,
            error = %err,
            "failed to persist cleared stale skipped_update_version"
        );
    }
    true
}
