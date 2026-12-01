//! Single-writer CQRS [`AppCoordinator`] and [`MihomoCoordinatorBuilder`].

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::stream::{self, StreamExt};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use verve_compiler::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompilerPipeline,
    QuickJsScriptEngine, RuntimeInjectionConfig, ScriptEngine, TunInjectionConfig,
    insert_quick_rule_dedup, normalize_quick_rule,
};
use verve_config::{
    ConfigError, ConfigManager, DnsConfig, ExternalControllerConfig, HotkeysConfig,
    LocalMachineConfig, ProfileEntry, ProfileSource, ProfileUsage, StateStore, SyncableConfig,
    TunConfig, WebDavConfig,
};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor, KernelError,
    KernelSupervisor, LogLevel, ProviderKind, ProxyKernel, ProxyMode, ProxyProviderInfo,
    ProxyTopology, RuleSnapshot, ServiceIpcClient,
};
use verve_kernel_mihomo::{
    DEFAULT_PREFLIGHT_TIMEOUT, MihomoKernel, MihomoKernelConfig, discover_mihomo_binary,
};
use verve_sync::{
    BackupMeta, DynBackupBackend, WebDavBackend, WebDavEndpoint, create_encrypted_archive,
    export_encrypted_archive_to_file, restore_encrypted_archive,
    restore_encrypted_archive_from_file,
};
use verve_sys::{
    AutoLaunchBackend, GlobalHotkeyManager, HotkeyAction, HotkeySpec, HotkeySyncReport,
    InMemoryAutoLaunchBackend, InMemorySystemProxyBackend, OsAutoLaunchBackend, OsEvent,
    OsEventBus, OsSystemProxyBackend, SysError, SystemProxyBackend, SystemProxyManager,
    SystemProxySnapshot, trim_process_working_set,
};

use crate::commands::{
    AppCommand, AppDirectories, BatchRefreshResult, CommandBus, OverrideCompileReport,
    OverrideTarget, ServiceControlAction,
};
use crate::diagnostics::{
    DiagnosticBuildInput, DiagnosticPreview, build_diagnostic_preview, write_diagnostic_bundle_zip,
    write_logs_text_file,
};
use crate::error::CoreError;
use crate::exit_ip::{ExitIpLookup, ReqwestExitIpLookup};
use crate::service_ipc::{OsServiceControlBackend, ServiceControlBackend};
use crate::snapshot::{
    AppSnapshot, ProfilesSlice, RuntimeSlice, ServiceStatus, SettingsSlice, SnapshotStore,
};
use crate::subscription::{
    FetchOptions, ReqwestSubscriptionFetcher, SubscriptionFetcher, generate_profile_id,
    infer_profile_name, validate_profile_yaml,
};
use crate::telemetry::{
    DEFAULT_CLOSED_CONNECTIONS_CAPACITY, DEFAULT_LOG_CAPACITY, DEFAULT_TRAFFIC_HISTORY_CAPACITY,
    TelemetryHub,
};
use crate::updater::{GitHubUpdateChecker, UpdateCheckResult, UpdateChecker};

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_COMMAND_BUFFER_CAPACITY: usize = 64;
const MAX_CONCURRENT_DELAY_TESTS: usize = 8;
const AUTO_UPDATE_TICK_SECS: u64 = 60;

/// Configuration parameters for spawning an [`AppCoordinator`].
#[derive(Clone)]
pub struct CoordinatorConfig {
    /// Local control-plane IPC endpoint injected into compiled profiles.
    pub control_endpoint: ControlEndpoint,
    /// Optional explicit override path to the proxy kernel binary.
    pub kernel_binary_path: Option<PathBuf>,
    /// Maximum time to wait for a newly spawned kernel's control plane to respond.
    pub startup_timeout: Duration,
    /// Bounded capacity of the coordinator command channel.
    pub command_buffer_capacity: usize,
    /// Maximum number of samples retained in [`crate::TelemetrySlice::traffic_history`].
    pub traffic_history_capacity: usize,
    /// Maximum number of log entries retained in [`crate::ActivitySlice::logs`].
    pub log_capacity: usize,
    /// Maximum number of closed connections retained in [`crate::ActivitySlice::closed_connections`].
    pub closed_connections_capacity: usize,
    /// Optional override backend for OS system proxy takeover (defaults to [`OsSystemProxyBackend`]
    /// or [`InMemorySystemProxyBackend`] when `VERVE_DRY_RUN_SYSPROXY=1`).
    pub system_proxy_backend: Option<Arc<dyn SystemProxyBackend>>,
    /// Optional privileged `verve-service` IPC client used when `local.service_mode_enabled` is `true`.
    pub service_ipc_client: Option<Arc<dyn ServiceIpcClient>>,
    /// Optional override remote subscription HTTP fetcher (defaults to [`ReqwestSubscriptionFetcher`]).
    pub subscription_fetcher: Option<Arc<dyn SubscriptionFetcher>>,
    /// Optional override OS login auto-launch backend (defaults to [`OsAutoLaunchBackend`]
    /// or [`InMemoryAutoLaunchBackend`] when `VERVE_DRY_RUN_SYSPROXY=1`).
    pub auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    /// Optional override service install/uninstall backend (defaults to [`OsServiceControlBackend`]).
    pub service_control_backend: Option<Arc<dyn ServiceControlBackend>>,
    /// Optional override backup/sync backend for WebDAV commands (useful for deterministic tests).
    pub backup_backend: Option<Arc<dyn DynBackupBackend>>,
    /// Optional override release update checker (defaults to [`GitHubUpdateChecker`]).
    pub update_checker: Option<Arc<dyn UpdateChecker>>,
    /// Optional override on-demand exit IP lookup client (defaults to [`ReqwestExitIpLookup`]).
    pub exit_ip_lookup: Option<Arc<dyn ExitIpLookup>>,
    /// Optional shared OS event bus for global hotkey registration and event dispatch.
    pub os_events: Option<OsEventBus>,
}

impl fmt::Debug for CoordinatorConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoordinatorConfig")
            .field("control_endpoint", &self.control_endpoint)
            .field("kernel_binary_path", &self.kernel_binary_path)
            .field("startup_timeout", &self.startup_timeout)
            .field("command_buffer_capacity", &self.command_buffer_capacity)
            .field("traffic_history_capacity", &self.traffic_history_capacity)
            .field("log_capacity", &self.log_capacity)
            .field(
                "closed_connections_capacity",
                &self.closed_connections_capacity,
            )
            .field(
                "has_custom_system_proxy_backend",
                &self.system_proxy_backend.is_some(),
            )
            .field("has_service_ipc_client", &self.service_ipc_client.is_some())
            .field(
                "has_custom_subscription_fetcher",
                &self.subscription_fetcher.is_some(),
            )
            .field(
                "has_custom_auto_launch_backend",
                &self.auto_launch_backend.is_some(),
            )
            .field(
                "has_custom_service_control_backend",
                &self.service_control_backend.is_some(),
            )
            .field("has_custom_backup_backend", &self.backup_backend.is_some())
            .field("has_custom_update_checker", &self.update_checker.is_some())
            .field("has_custom_exit_ip_lookup", &self.exit_ip_lookup.is_some())
            .field("has_os_events", &self.os_events.is_some())
            .finish()
    }
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            control_endpoint: ControlEndpoint::default_for_session("default"),
            kernel_binary_path: None,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            command_buffer_capacity: DEFAULT_COMMAND_BUFFER_CAPACITY,
            traffic_history_capacity: DEFAULT_TRAFFIC_HISTORY_CAPACITY,
            log_capacity: DEFAULT_LOG_CAPACITY,
            closed_connections_capacity: DEFAULT_CLOSED_CONNECTIONS_CAPACITY,
            system_proxy_backend: None,
            service_ipc_client: None,
            subscription_fetcher: None,
            auto_launch_backend: None,
            service_control_backend: None,
            backup_backend: None,
            update_checker: None,
            exit_ip_lookup: None,
            os_events: None,
        }
    }
}

/// Handle to a running [`AppCoordinator`] task exposing its command bus, snapshots, and telemetry hub.
pub struct CoordinatorHandle<K: ProxyKernel> {
    bus: CommandBus,
    snapshots: Arc<SnapshotStore>,
    telemetry: TelemetryHub<K>,
    kernel: Arc<K>,
    task: Option<JoinHandle<()>>,
}

impl<K: ProxyKernel> CoordinatorHandle<K> {
    /// Returns a reference to the clonable [`CommandBus`].
    pub fn bus(&self) -> &CommandBus {
        &self.bus
    }

    /// Returns the shared [`SnapshotStore`].
    pub fn snapshots(&self) -> &Arc<SnapshotStore> {
        &self.snapshots
    }

    /// Returns the current [`AppSnapshot`] via lock-free load.
    pub fn snapshot(&self) -> Arc<AppSnapshot> {
        self.snapshots.snapshot()
    }

    /// Returns the [`TelemetryHub`] for acquiring RAII [`crate::TelemetryLease`] instances.
    pub fn telemetry(&self) -> &TelemetryHub<K> {
        &self.telemetry
    }

    /// Returns a shared handle to the underlying [`ProxyKernel`].
    pub fn kernel(&self) -> &Arc<K> {
        &self.kernel
    }

    /// Shuts down the coordinator cleanly and awaits background task exit.
    pub async fn shutdown(&mut self) -> Result<(), CoreError> {
        let send_res = self.bus.shutdown().await;
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        send_res
    }
}

/// Ergonomic builder wiring the real Mihomo backend stack into [`AppCoordinator`].
pub struct MihomoCoordinatorBuilder {
    root_dir: PathBuf,
    binary_path: Option<PathBuf>,
    control_endpoint: Option<ControlEndpoint>,
    secret: Option<String>,
    request_timeout: Duration,
    preflight_timeout: Duration,
    startup_timeout: Duration,
    script_engine: Arc<dyn ScriptEngine>,
    command_buffer_capacity: usize,
    traffic_history_capacity: usize,
    log_capacity: usize,
    closed_connections_capacity: usize,
    system_proxy_backend: Option<Arc<dyn SystemProxyBackend>>,
    service_ipc_client: Option<Arc<dyn ServiceIpcClient>>,
    subscription_fetcher: Option<Arc<dyn SubscriptionFetcher>>,
    auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    service_control_backend: Option<Arc<dyn ServiceControlBackend>>,
    backup_backend: Option<Arc<dyn DynBackupBackend>>,
    update_checker: Option<Arc<dyn UpdateChecker>>,
    exit_ip_lookup: Option<Arc<dyn ExitIpLookup>>,
    os_events: Option<OsEventBus>,
}

impl MihomoCoordinatorBuilder {
    /// Creates a new builder rooted at application data directory `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            binary_path: None,
            control_endpoint: None,
            secret: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            script_engine: Arc::new(QuickJsScriptEngine),
            command_buffer_capacity: DEFAULT_COMMAND_BUFFER_CAPACITY,
            traffic_history_capacity: DEFAULT_TRAFFIC_HISTORY_CAPACITY,
            log_capacity: DEFAULT_LOG_CAPACITY,
            closed_connections_capacity: DEFAULT_CLOSED_CONNECTIONS_CAPACITY,
            system_proxy_backend: None,
            service_ipc_client: None,
            subscription_fetcher: None,
            auto_launch_backend: None,
            service_control_backend: None,
            backup_backend: None,
            update_checker: None,
            exit_ip_lookup: None,
            os_events: None,
        }
    }

    /// Overrides the Mihomo executable path instead of auto-discovering.
    pub fn binary_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.binary_path = Some(path.into());
        self
    }

    /// Sets the local Named Pipe / Unix Domain Socket control endpoint.
    pub fn control_endpoint(mut self, endpoint: ControlEndpoint) -> Self {
        self.control_endpoint = Some(endpoint);
        self
    }

    /// Sets an optional Bearer secret for Mihomo's controller API.
    pub fn secret(mut self, secret: impl Into<String>) -> Self {
        self.secret = Some(secret.into());
        self
    }

    /// Sets the per-request IPC timeout used by [`MihomoKernel`].
    pub fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Sets the timeout for `mihomo -t` configuration preflight validation.
    pub fn preflight_timeout(mut self, timeout: Duration) -> Self {
        self.preflight_timeout = timeout;
        self
    }

    /// Sets the startup readiness timeout when launching Mihomo.
    pub fn startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// Supplies a custom [`ScriptEngine`] for JS profile/global override stages.
    pub fn script_engine(mut self, engine: Arc<dyn ScriptEngine>) -> Self {
        self.script_engine = engine;
        self
    }

    /// Sets the command channel capacity.
    pub fn command_buffer_capacity(mut self, capacity: usize) -> Self {
        self.command_buffer_capacity = capacity.max(1);
        self
    }

    /// Sets the bounded capacity of [`crate::TelemetrySlice::traffic_history`].
    pub fn traffic_history_capacity(mut self, capacity: usize) -> Self {
        self.traffic_history_capacity = capacity;
        self
    }

    /// Sets the bounded capacity of [`crate::ActivitySlice::logs`].
    pub fn log_capacity(mut self, capacity: usize) -> Self {
        self.log_capacity = capacity;
        self
    }

    /// Overrides the OS system proxy backend (useful for dry-run / headless verification).
    pub fn system_proxy_backend(mut self, backend: Arc<dyn SystemProxyBackend>) -> Self {
        self.system_proxy_backend = Some(backend);
        self
    }

    /// Supplies a [`ServiceIpcClient`] used when `local.service_mode_enabled` is enabled.
    pub fn service_ipc_client(mut self, client: Arc<dyn ServiceIpcClient>) -> Self {
        self.service_ipc_client = Some(client);
        self
    }

    /// Overrides the remote subscription HTTP fetcher.
    pub fn subscription_fetcher(mut self, fetcher: Arc<dyn SubscriptionFetcher>) -> Self {
        self.subscription_fetcher = Some(fetcher);
        self
    }

    /// Overrides the OS login auto-launch backend.
    pub fn auto_launch_backend(mut self, backend: Arc<dyn AutoLaunchBackend>) -> Self {
        self.auto_launch_backend = Some(backend);
        self
    }

    /// Overrides the backup/sync backend used by WebDAV commands.
    pub fn backup_backend(mut self, backend: Arc<dyn DynBackupBackend>) -> Self {
        self.backup_backend = Some(backend);
        self
    }

    /// Overrides the release update checker used by `CheckForUpdates`.
    pub fn update_checker(mut self, checker: Arc<dyn UpdateChecker>) -> Self {
        self.update_checker = Some(checker);
        self
    }

    /// Overrides the OS service install/uninstall backend.
    pub fn service_control_backend(mut self, backend: Arc<dyn ServiceControlBackend>) -> Self {
        self.service_control_backend = Some(backend);
        self
    }

    /// Sets the bounded capacity of [`crate::ActivitySlice::closed_connections`].
    pub fn closed_connections_capacity(mut self, capacity: usize) -> Self {
        self.closed_connections_capacity = capacity;
        self
    }

    /// Overrides the on-demand exit IP lookup client used by `LookupExitIp`.
    pub fn exit_ip_lookup(mut self, lookup: Arc<dyn ExitIpLookup>) -> Self {
        self.exit_ip_lookup = Some(lookup);
        self
    }

    /// Shares an [`OsEventBus`] with the coordinator for global hotkey registration and dispatch.
    pub fn os_events(mut self, bus: OsEventBus) -> Self {
        self.os_events = Some(bus);
        self
    }

    /// Opens configuration storage, resolves the Mihomo binary, and spawns [`AppCoordinator`].
    pub fn spawn(self) -> Result<CoordinatorHandle<MihomoKernel>, CoreError> {
        let config_manager = ConfigManager::open(&self.root_dir)?;
        let syncable = config_manager.load_syncable()?;
        let local = config_manager.load_local()?;
        let binary_path = self
            .binary_path
            .or_else(|| local.mihomo_binary_path.clone())
            .or_else(|| discover_mihomo_binary(None))
            .ok_or(CoreError::KernelBinaryNotFound)?;

        let control_endpoint = self
            .control_endpoint
            .unwrap_or_else(|| ControlEndpoint::default_for_session("default"));

        let initial_secret = self.secret.or_else(|| {
            (syncable.external_controller.enabled
                && !syncable.external_controller.secret.is_empty())
            .then(|| syncable.external_controller.secret.clone())
        });

        let kernel = Arc::new(MihomoKernel::new(MihomoKernelConfig {
            binary_path: binary_path.clone(),
            work_dir: config_manager.runtime_dir(),
            endpoint: control_endpoint.clone(),
            secret: initial_secret,
            request_timeout: self.request_timeout,
            preflight_timeout: self.preflight_timeout,
        }));

        let compiler = CompilerPipeline::new(self.script_engine);
        let supervisor = if local.service_mode_enabled
            && let Some(ref client) = self.service_ipc_client
        {
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::clone(client),
                "mihomo",
                control_endpoint.as_str_lossy().into_owned(),
            ))
        } else {
            KernelSupervisor::Direct(DirectProcessSupervisor::new())
        };
        let coord_config = CoordinatorConfig {
            control_endpoint,
            kernel_binary_path: Some(binary_path),
            startup_timeout: self.startup_timeout,
            command_buffer_capacity: self.command_buffer_capacity,
            traffic_history_capacity: self.traffic_history_capacity,
            log_capacity: self.log_capacity,
            closed_connections_capacity: self.closed_connections_capacity,
            system_proxy_backend: self.system_proxy_backend,
            service_ipc_client: self.service_ipc_client,
            subscription_fetcher: self.subscription_fetcher,
            auto_launch_backend: self.auto_launch_backend,
            service_control_backend: self.service_control_backend,
            backup_backend: self.backup_backend,
            update_checker: self.update_checker,
            exit_ip_lookup: self.exit_ip_lookup,
            os_events: self.os_events,
        };

        AppCoordinator::spawn_with_loaded(
            config_manager,
            syncable,
            local,
            compiler,
            supervisor,
            kernel,
            coord_config,
        )
    }
}

#[derive(Clone)]
struct SharedSystemProxyBackend(Arc<dyn SystemProxyBackend>);

impl SystemProxyBackend for SharedSystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        self.0.get_current()
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        self.0.apply(snapshot)
    }
}

fn is_dry_run_env() -> bool {
    std::env::var_os("VERVE_DRY_RUN_SYSPROXY")
        .is_some_and(|val| val == "1" || val.eq_ignore_ascii_case("true"))
}

fn default_system_proxy_backend() -> Arc<dyn SystemProxyBackend> {
    if is_dry_run_env() {
        Arc::new(InMemorySystemProxyBackend::default())
    } else {
        Arc::new(OsSystemProxyBackend)
    }
}

fn default_auto_launch_backend(
    silent_start: bool,
) -> Result<Arc<dyn AutoLaunchBackend>, CoreError> {
    if is_dry_run_env() {
        return Ok(Arc::new(InMemoryAutoLaunchBackend::default()));
    }
    let exe = std::env::current_exe().map_err(|err| CoreError::Sys(SysError::Io(err)))?;
    let args: &[&str] = if silent_start { &["--silent"] } else { &[] };
    let backend = OsAutoLaunchBackend::new("Verve", &exe, args)?;
    Ok(Arc::new(backend))
}

/// Single-writer CQRS orchestrator serializing configuration, compilation, and kernel control.
pub struct AppCoordinator<K: ProxyKernel> {
    config_manager: ConfigManager,
    state_store: StateStore,
    syncable: SyncableConfig,
    local: LocalMachineConfig,
    compiler: Arc<CompilerPipeline>,
    supervisor: KernelSupervisor,
    kernel: Arc<K>,
    snapshots: Arc<SnapshotStore>,
    telemetry: TelemetryHub<K>,
    sysproxy_manager: SystemProxyManager<SharedSystemProxyBackend>,
    subscription_fetcher: Arc<dyn SubscriptionFetcher>,
    auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    has_custom_auto_launch_backend: bool,
    service_control_backend: Arc<dyn ServiceControlBackend>,
    backup_backend: Option<Arc<dyn DynBackupBackend>>,
    update_checker: Arc<dyn UpdateChecker>,
    exit_ip_lookup: Arc<dyn ExitIpLookup>,
    os_events: Option<OsEventBus>,
    hotkey_manager: Option<GlobalHotkeyManager>,
    last_webdav_sync_unix_secs: Option<i64>,
    last_log_cleanup_unix_secs: Option<i64>,
    config: CoordinatorConfig,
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
        let syncable = config_manager.load_syncable()?;
        let local = config_manager.load_local()?;
        Self::spawn_with_loaded(
            config_manager,
            syncable,
            local,
            compiler,
            supervisor,
            kernel,
            config,
        )
    }

    fn spawn_with_loaded(
        config_manager: ConfigManager,
        mut syncable: SyncableConfig,
        local: LocalMachineConfig,
        compiler: CompilerPipeline,
        supervisor: KernelSupervisor,
        kernel: Arc<K>,
        config: CoordinatorConfig,
    ) -> Result<CoordinatorHandle<K>, CoreError> {
        let state_store = config_manager.open_state_store()?;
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
            .unwrap_or_else(|| Arc::new(OsServiceControlBackend));
        let backup_backend = config.backup_backend.clone();
        let update_checker = config
            .update_checker
            .clone()
            .unwrap_or_else(|| Arc::new(GitHubUpdateChecker::default()));
        let exit_ip_lookup = config
            .exit_ip_lookup
            .clone()
            .unwrap_or_else(|| Arc::new(ReqwestExitIpLookup::default()));
        let os_events = config.os_events.clone();

        if syncable.external_controller.enabled && !syncable.external_controller.secret.is_empty() {
            kernel.set_secret(Some(syncable.external_controller.secret.clone()));
        }

        match sysproxy_manager.heal_if_crashed() {
            Ok(true) => {
                tracing::warn!(
                    "healed stale system proxy takeover marker from previous unclean exit"
                );
                if syncable.system_proxy_enabled {
                    syncable.system_proxy_enabled = false;
                    config_manager.save_syncable(&syncable)?;
                }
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

        let initial_snapshot = AppSnapshot {
            runtime: Arc::new(RuntimeSlice {
                revision: 0,
                proxy_mode: parse_proxy_mode(&syncable.proxy_mode),
                kernel_running: supervisor.is_running(),
                kernel_pid: supervisor.pid(),
                kernel_version: None,
                kernel_started_at_unix_secs: None,
                active_profile_id: syncable.active_profile_id.clone(),
                active_profile_name,
                mixed_port: syncable.mixed_port,
                system_proxy_enabled: syncable.system_proxy_enabled,
                tun_enabled: syncable.tun_enabled,
                control_endpoint: Some(config.control_endpoint.clone()),
                service_status: ServiceStatus::Unknown,
                last_error: None,
            }),
            profiles: Arc::new(ProfilesSlice {
                revision: 0,
                profiles: syncable.profiles.clone(),
                usages,
                active_profile_id: syncable.active_profile_id.clone(),
                refreshing_profile_ids: std::collections::BTreeSet::new(),
                global_merge_enabled: syncable.global_merge_enabled,
                global_script_enabled: syncable.global_script_enabled,
                quick_rules: syncable.quick_rules.clone(),
                last_compile_diagnostic: None,
                last_compile_diagnostics: Vec::new(),
                last_compile_logs: Vec::new(),
            }),
            settings: Arc::new(SettingsSlice {
                revision: 0,
                syncable: syncable.clone(),
                local: local.clone(),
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
        let bus = CommandBus::new(tx);

        let mut coordinator = Self {
            config_manager,
            state_store,
            syncable,
            local,
            compiler: Arc::new(compiler),
            supervisor,
            kernel: Arc::clone(&kernel),
            snapshots: Arc::clone(&snapshots),
            telemetry: telemetry.clone(),
            sysproxy_manager,
            subscription_fetcher,
            auto_launch_backend,
            has_custom_auto_launch_backend,
            service_control_backend,
            backup_backend,
            update_checker,
            exit_ip_lookup,
            os_events,
            hotkey_manager: None,
            last_webdav_sync_unix_secs: None,
            last_log_cleanup_unix_secs: None,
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

        let task = tokio::spawn(coordinator.run_loop(rx));

        Ok(CoordinatorHandle {
            bus,
            snapshots,
            telemetry,
            kernel,
            task: Some(task),
        })
    }

    async fn run_loop(mut self, mut rx: mpsc::Receiver<AppCommand>) {
        // Defer startup expired-log cleanup off the synchronous spawn path into a blocking task.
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

        let mut os_rx = self.os_events.as_ref().map(OsEventBus::subscribe);
        let mut auto_update_tick =
            tokio::time::interval(Duration::from_secs(AUTO_UPDATE_TICK_SECS));
        auto_update_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate t=0 tick so startup is not delayed by network refreshes.
        auto_update_tick.tick().await;

        loop {
            tokio::select! {
                maybe_cmd = rx.recv() => {
                    let Some(command) = maybe_cmd else {
                        break;
                    };
                    if self.dispatch_command(command).await {
                        return;
                    }
                }
                os_event = recv_optional_os_event(&mut os_rx), if os_rx.is_some() => {
                    match os_event {
                        Ok(OsEvent::HotkeyTriggered(action)) => {
                            self.handle_hotkey_triggered(action).await;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "coordinator os_events subscriber lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            os_rx = None;
                        }
                    }
                }
                _ = auto_update_tick.tick() => {
                    self.check_due_profile_updates().await;
                    self.check_due_log_cleanup();
                    self.check_due_webdav_sync().await;
                }
            }
        }

        // Channel closed without explicit Shutdown command: clean up deterministically.
        let _ = self.handle_shutdown().await;
    }

    async fn dispatch_command(&mut self, command: AppCommand) -> bool {
        match command {
            AppCommand::ImportLocalProfile {
                id,
                name,
                raw_yaml,
                merge_yaml,
                reply,
            } => {
                let res = self.handle_import_local_profile(id, name, raw_yaml, merge_yaml);
                send_reply("import_local_profile", reply, res);
            }
            AppCommand::ImportRemoteProfile { url, name, reply } => {
                let res = self.handle_import_remote_profile(url, name).await;
                send_reply("import_remote_profile", reply, res);
            }
            AppCommand::RefreshProfile { profile_id, reply } => {
                let res = self.handle_refresh_profile(&profile_id).await;
                send_reply("refresh_profile", reply, res);
            }
            AppCommand::RefreshAllProfiles { reply } => {
                let res = self.handle_refresh_all_profiles().await;
                send_reply("refresh_all_profiles", reply, res);
            }
            AppCommand::UpdateProfileMeta {
                profile_id,
                name,
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                reply,
            } => {
                let res = self.handle_update_profile_meta(
                    &profile_id,
                    name,
                    url,
                    update_interval_mins,
                    use_proxy,
                    user_agent,
                    timeout_secs,
                );
                send_reply("update_profile_meta", reply, res);
            }
            AppCommand::ReadOverrideContent { target, reply } => {
                let res = self.handle_read_override_content(&target);
                send_reply("read_override_content", reply, res);
            }
            AppCommand::SaveOverrideContent {
                target,
                content,
                reply,
            } => {
                let res = self.handle_save_override_content(target, content).await;
                send_reply("save_override_content", reply, res);
            }
            AppCommand::PreviewCompile {
                profile_id,
                draft,
                reply,
            } => {
                let res = self.handle_preview_compile(profile_id, draft).await;
                send_reply("preview_compile", reply, res);
            }
            AppCommand::SetGlobalOverridesEnabled {
                merge_enabled,
                script_enabled,
                reply,
            } => {
                let res = self
                    .handle_set_global_overrides_enabled(merge_enabled, script_enabled)
                    .await;
                send_reply("set_global_overrides_enabled", reply, res);
            }
            AppCommand::ResolveOverrideFilePath { target, reply } => {
                let res = self.handle_resolve_override_file_path(&target);
                send_reply("resolve_override_file_path", reply, res);
            }
            AppCommand::AddQuickRule { rule, reply } => {
                let res = self.handle_add_quick_rule(rule).await;
                send_reply("add_quick_rule", reply, res);
            }
            AppCommand::RemoveQuickRule { rule, reply } => {
                let res = self.handle_remove_quick_rule(rule).await;
                send_reply("remove_quick_rule", reply, res);
            }
            AppCommand::DeleteProfile { profile_id, reply } => {
                let res = self.handle_delete_profile(&profile_id).await;
                send_reply("delete_profile", reply, res);
            }
            AppCommand::ReorderProfiles { ordered_ids, reply } => {
                let res = self.handle_reorder_profiles(ordered_ids);
                send_reply("reorder_profiles", reply, res);
            }
            AppCommand::ActivateProfile { profile_id, reply } => {
                let res = self.handle_activate_profile(&profile_id).await;
                send_reply("activate_profile", reply, res);
            }
            AppCommand::StartKernel { reply } => {
                let res = self.handle_start_kernel().await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("start_kernel", reply, res);
            }
            AppCommand::StopKernel { reply } => {
                let res = self.handle_stop_kernel().await;
                send_reply("stop_kernel", reply, res);
            }
            AppCommand::RestartKernel { reply } => {
                let res = self.handle_restart_kernel().await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("restart_kernel", reply, res);
            }
            AppCommand::RefreshProxies { reply } => {
                let res = self.refresh_proxies_internal().await;
                send_reply("refresh_proxies", reply, res);
            }
            AppCommand::SelectProxy { group, node, reply } => {
                let res = self.handle_select_proxy(&group, &node).await;
                send_reply("select_proxy", reply, res);
            }
            AppCommand::UnfixProxy { group, reply } => {
                let res = self.handle_unfix_proxy(&group).await;
                send_reply("unfix_proxy", reply, res);
            }
            AppCommand::TestDelay {
                node,
                url,
                timeout,
                reply,
            } => {
                let res = self.handle_test_delay(&node, &url, timeout).await;
                send_reply("test_delay", reply, res);
            }
            AppCommand::TestGroupDelay {
                group,
                url,
                timeout,
                reply,
            } => {
                let res = self.handle_test_group_delay(&group, &url, timeout).await;
                send_reply("test_group_delay", reply, res);
            }
            AppCommand::TestAllGroupsDelay {
                url,
                timeout,
                reply,
            } => {
                let res = self.handle_test_all_groups_delay(&url, timeout).await;
                send_reply("test_all_groups_delay", reply, res);
            }
            AppCommand::SetProxyMode { mode, reply } => {
                let res = self.handle_set_proxy_mode(mode).await;
                send_reply("set_proxy_mode", reply, res);
            }
            AppCommand::SetSystemProxy { enabled, reply } => {
                let res = self.handle_set_system_proxy(enabled);
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("set_system_proxy", reply, res);
            }
            AppCommand::SetTunEnabled { enabled, reply } => {
                let res = self.handle_set_tun_enabled(enabled).await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("set_tun_enabled", reply, res);
            }
            AppCommand::UpdateNetworkSettings {
                mixed_port,
                allow_lan,
                ipv6,
                system_proxy_bypass,
                reply,
            } => {
                let res = self
                    .handle_update_network_settings(
                        mixed_port,
                        allow_lan,
                        ipv6,
                        system_proxy_bypass,
                    )
                    .await;
                send_reply("update_network_settings", reply, res);
            }
            AppCommand::UpdateTunSettings {
                tun,
                tun_interface_name,
                reply,
            } => {
                let res = self
                    .handle_update_tun_settings(tun, tun_interface_name)
                    .await;
                send_reply("update_tun_settings", reply, res);
            }
            AppCommand::SetThemeMode { mode, reply } => {
                let res = self.handle_set_theme_mode(mode);
                send_reply("set_theme_mode", reply, res);
            }
            AppCommand::SetThemeSeedColor { seed_argb, reply } => {
                let res = self.handle_set_theme_seed_color(seed_argb);
                send_reply("set_theme_seed_color", reply, res);
            }
            AppCommand::SetLocale { locale, reply } => {
                let res = self.handle_set_locale(locale);
                send_reply("set_locale", reply, res);
            }
            AppCommand::SetAutoLaunch { enabled, reply } => {
                let res = self.handle_set_auto_launch(enabled);
                send_reply("set_auto_launch", reply, res);
            }
            AppCommand::SetServiceMode { enabled, reply } => {
                let res = self.handle_set_service_mode(enabled).await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("set_service_mode", reply, res);
            }
            AppCommand::ServiceAction { action, reply } => {
                let res = self.handle_service_action(action).await;
                send_reply("service_action", reply, res);
            }
            AppCommand::RefreshRules { reply } => {
                let res = self.handle_refresh_rules().await;
                send_reply("refresh_rules", reply, res);
            }
            AppCommand::CloseConnection { id, reply } => {
                let res = self.handle_close_connection(id).await;
                send_reply("close_connection", reply, res);
            }
            AppCommand::ClearLogs { reply } => {
                self.handle_clear_logs();
                send_reply("clear_logs", reply, Ok(()));
            }
            AppCommand::ClearClosedConnections { reply } => {
                self.handle_clear_closed_connections();
                send_reply("clear_closed_connections", reply, Ok(()));
            }
            AppCommand::ExportLogsText { output_path, reply } => {
                let res = self.handle_export_logs_text(output_path).await;
                send_reply("export_logs_text", reply, res);
            }
            AppCommand::UpdateProvider { kind, name, reply } => {
                let res = self.handle_update_provider(kind, &name).await;
                send_reply("update_provider", reply, res);
            }
            AppCommand::UpdateAllProviders { kind, reply } => {
                let res = self.handle_update_all_providers(kind).await;
                send_reply("update_all_providers", reply, res);
            }
            AppCommand::RefreshProxyProviders { reply } => {
                let res = self.handle_refresh_proxy_providers().await;
                send_reply("refresh_proxy_providers", reply, res);
            }
            AppCommand::HealthCheckProxyProvider {
                name,
                url,
                timeout,
                reply,
            } => {
                let res = self
                    .handle_health_check_proxy_provider(&name, &url, timeout)
                    .await;
                send_reply("health_check_proxy_provider", reply, res);
            }
            AppCommand::UpdateKernelSettings {
                log_level,
                unified_delay,
                auto_close_connections,
                default_delay_test_url,
                default_delay_test_timeout_ms,
                reply,
            } => {
                let res = self
                    .handle_update_kernel_settings(
                        log_level,
                        unified_delay,
                        auto_close_connections,
                        default_delay_test_url,
                        default_delay_test_timeout_ms,
                    )
                    .await;
                send_reply("update_kernel_settings", reply, res);
            }
            AppCommand::UpdateDnsSettings { dns, reply } => {
                let res = self.handle_update_dns_settings(dns).await;
                send_reply("update_dns_settings", reply, res);
            }
            AppCommand::UpdateGeoData { reply } => {
                let res = self.handle_update_geodata().await;
                send_reply("update_geodata", reply, res);
            }
            AppCommand::SetSilentStart { enabled, reply } => {
                let res = self.handle_set_silent_start(enabled);
                send_reply("set_silent_start", reply, res);
            }
            AppCommand::SetLogRetentionDays { days, reply } => {
                let res = self.handle_set_log_retention_days(days);
                send_reply("set_log_retention_days", reply, res);
            }
            AppCommand::CleanupLogsNow { reply } => {
                let res = self.handle_cleanup_logs_now();
                send_reply("cleanup_logs_now", reply, res);
            }
            AppCommand::ExportLocalBackup {
                dest_path,
                passphrase,
                reply,
            } => {
                let res = self.handle_export_local_backup(dest_path, passphrase).await;
                send_reply("export_local_backup", reply, res);
            }
            AppCommand::RestoreLocalBackup {
                src_path,
                passphrase,
                reply,
            } => {
                let res = self.handle_restore_local_backup(src_path, passphrase).await;
                send_reply("restore_local_backup", reply, res);
            }
            AppCommand::UpdateWebDavSettings { webdav, reply } => {
                let res = self.handle_update_webdav_settings(webdav);
                send_reply("update_webdav_settings", reply, res);
            }
            AppCommand::TestWebDavConnection { webdav, reply } => {
                let res = self.handle_test_webdav_connection(webdav).await;
                send_reply("test_webdav_connection", reply, res);
            }
            AppCommand::WebDavBackupNow { passphrase, reply } => {
                let res = self.handle_webdav_backup_now(passphrase).await;
                send_reply("webdav_backup_now", reply, res);
            }
            AppCommand::WebDavListSnapshots { reply } => {
                let res = self.handle_webdav_list_snapshots().await;
                send_reply("webdav_list_snapshots", reply, res);
            }
            AppCommand::WebDavRestoreSnapshot {
                id,
                passphrase,
                reply,
            } => {
                let res = self.handle_webdav_restore_snapshot(id, passphrase).await;
                send_reply("webdav_restore_snapshot", reply, res);
            }
            AppCommand::WebDavDeleteSnapshot { id, reply } => {
                let res = self.handle_webdav_delete_snapshot(id).await;
                send_reply("webdav_delete_snapshot", reply, res);
            }
            AppCommand::GetAppDirectories { reply } => {
                let res = Ok(self.handle_get_app_directories());
                send_reply("get_app_directories", reply, res);
            }
            AppCommand::CheckForUpdates { reply } => {
                let res = self.handle_check_for_updates().await;
                send_reply("check_for_updates", reply, res);
            }
            AppCommand::ResetDefaultSettings {
                preserve_profiles,
                reply,
            } => {
                let res = self.handle_reset_default_settings(preserve_profiles).await;
                send_reply("reset_default_settings", reply, res);
            }
            AppCommand::LookupExitIp { reply } => {
                self.handle_lookup_exit_ip(reply);
            }
            AppCommand::UpdateExternalControllerSettings { config, reply } => {
                let res = self
                    .handle_update_external_controller_settings(config)
                    .await;
                send_reply("update_external_controller_settings", reply, res);
            }
            AppCommand::UpdateHotkeys { hotkeys, reply } => {
                let res = self.handle_update_hotkeys(hotkeys);
                send_reply("update_hotkeys", reply, res);
            }
            AppCommand::SetConfirmOnExit { enabled, reply } => {
                let res = self.handle_set_confirm_on_exit(enabled);
                send_reply("set_confirm_on_exit", reply, res);
            }
            AppCommand::BuildDiagnosticPreview { reply } => {
                let res = self.handle_build_diagnostic_preview().await;
                send_reply("build_diagnostic_preview", reply, res);
            }
            AppCommand::ExportDiagnosticBundle { output_path, reply } => {
                let res = self.handle_export_diagnostic_bundle(output_path).await;
                send_reply("export_diagnostic_bundle", reply, res);
            }
            AppCommand::TrimIdleMemory { reply } => {
                let res = Ok(self.handle_trim_idle_memory());
                send_reply("trim_idle_memory", reply, res);
            }
            AppCommand::Shutdown { reply } => {
                let res = self.handle_shutdown().await;
                send_reply("shutdown", reply, res);
                return true;
            }
        }
        false
    }

    async fn check_due_profile_updates(&mut self) {
        let now = now_unix_secs();
        let due_ids: Vec<String> = self
            .syncable
            .profiles
            .iter()
            .filter_map(|profile| match profile.source {
                ProfileSource::Remote {
                    update_interval_mins: Some(mins),
                    ..
                } if mins > 0 => {
                    let interval_secs = i64::from(mins).saturating_mul(60);
                    let last_updated = self
                        .state_store
                        .get_profile_usage(&profile.id)
                        .ok()
                        .flatten()
                        .map(|u| u.updated_at_unix_secs);
                    let is_due = match last_updated {
                        Some(ts) => now.saturating_sub(ts) >= interval_secs,
                        None => true,
                    };
                    is_due.then(|| profile.id.clone())
                }
                _ => None,
            })
            .collect();

        for profile_id in due_ids {
            if let Err(err) = self.handle_refresh_profile(&profile_id).await {
                tracing::warn!(
                    profile_id = %profile_id,
                    error = %err,
                    "scheduled profile auto-update failed"
                );
            }
        }
    }

    fn handle_import_local_profile(
        &mut self,
        id: String,
        name: String,
        raw_yaml: String,
        merge_yaml: Option<String>,
    ) -> Result<ProfileEntry, CoreError> {
        let file_name = format!("{id}.yaml");
        let merge_file_name = merge_yaml.as_ref().map(|_| format!("{id}.merge.yaml"));

        // Validate paths before writing files to disk.
        let _ = self.config_manager.profile_path(&file_name)?;
        if let Some(ref mf) = merge_file_name {
            let _ = self.config_manager.override_path(mf)?;
        }

        let existing_script = self
            .syncable
            .profiles
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.script_file_name.clone());

        let entry = ProfileEntry {
            id: id.clone(),
            name,
            source: ProfileSource::Local,
            file_name: file_name.clone(),
            merge_file_name: merge_file_name.clone(),
            script_file_name: existing_script,
        };

        let mut candidate_syncable = self.syncable.clone();
        if let Some(slot) = candidate_syncable.profiles.iter_mut().find(|p| p.id == id) {
            *slot = entry.clone();
        } else {
            candidate_syncable.profiles.push(entry.clone());
        }
        candidate_syncable.normalize_and_validate()?;

        self.config_manager
            .write_profile_yaml(&file_name, &raw_yaml)?;
        if let (Some(mf), Some(merge)) = (merge_file_name.as_deref(), merge_yaml.as_deref()) {
            self.config_manager.write_override_file(mf, merge)?;
        }

        self.syncable = candidate_syncable;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(entry)
    }

    async fn handle_import_remote_profile(
        &mut self,
        url: String,
        name: Option<String>,
    ) -> Result<ProfileEntry, CoreError> {
        let trimmed_url = url.trim();
        if trimmed_url.is_empty() {
            return Err(CoreError::InvalidInput(
                "subscription URL must not be empty".into(),
            ));
        }

        let fetched = self.subscription_fetcher.fetch(trimmed_url).await?;
        validate_profile_yaml(&fetched.raw_yaml)?;

        let resolved_name = name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .or(fetched.suggested_name)
            .or_else(|| infer_profile_name(trimmed_url, None, None))
            .unwrap_or_else(|| "Subscription".to_owned());

        let existing_ids: Vec<&str> = self
            .syncable
            .profiles
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        let id = generate_profile_id(&resolved_name, &existing_ids);
        let file_name = format!("{id}.yaml");
        let _ = self.config_manager.profile_path(&file_name)?;

        let entry = ProfileEntry {
            id: id.clone(),
            name: resolved_name,
            source: ProfileSource::Remote {
                url: trimmed_url.to_owned(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: None,
            },
            file_name: file_name.clone(),
            merge_file_name: None,
            script_file_name: None,
        };

        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.profiles.push(entry.clone());
        candidate_syncable.normalize_and_validate()?;

        self.config_manager
            .write_profile_yaml(&file_name, &fetched.raw_yaml)?;

        self.syncable = candidate_syncable;
        self.config_manager.save_syncable(&self.syncable)?;

        let now = now_unix_secs();
        let usage_record = if let Some(usage) = fetched.usage {
            let record = ProfileUsage {
                profile_id: id.clone(),
                upload_bytes: usage.upload_bytes,
                download_bytes: usage.download_bytes,
                total_bytes: usage.total_bytes,
                expire_unix_secs: usage.expire_unix_secs,
                updated_at_unix_secs: now,
            };
            self.state_store.upsert_profile_usage(&record)?;
            record
        } else {
            self.state_store.touch_profile_updated_at(&id, now)?
        };

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles
                .usages
                .insert(usage_record.profile_id.clone(), usage_record);
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(entry)
    }

    async fn handle_refresh_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<ProfileEntry, CoreError> {
        let profile = self
            .syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .cloned()
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        let (url, use_proxy, user_agent, timeout_secs) = match &profile.source {
            ProfileSource::Remote {
                url,
                use_proxy,
                user_agent,
                timeout_secs,
                ..
            } => (url.clone(), *use_proxy, user_agent.clone(), *timeout_secs),
            ProfileSource::Local => {
                return Err(CoreError::InvalidInput(format!(
                    "profile `{profile_id}` is a local profile and has no remote subscription URL"
                )));
            }
        };

        let mut fetch_options = FetchOptions {
            use_proxy,
            proxy_port: self.syncable.mixed_port,
            user_agent,
            ..FetchOptions::default()
        };
        if let Some(secs) = timeout_secs {
            fetch_options.timeout = Duration::from_secs(secs);
        }

        // Mark this profile as actively refreshing before the async fetch and always clear
        // the flag on error, cancellation, or completion.
        self.snapshots.publish_profiles(|profiles| {
            profiles
                .refreshing_profile_ids
                .insert(profile_id.to_owned());
        });
        struct RefreshStateGuard {
            snapshots: Arc<SnapshotStore>,
            profile_id: Option<String>,
        }
        impl Drop for RefreshStateGuard {
            fn drop(&mut self) {
                if let Some(id) = self.profile_id.take() {
                    self.snapshots.publish_profiles(|profiles| {
                        profiles.refreshing_profile_ids.remove(&id);
                    });
                }
            }
        }
        let mut refresh_guard = RefreshStateGuard {
            snapshots: Arc::clone(&self.snapshots),
            profile_id: Some(profile_id.to_owned()),
        };

        // Fetch and validate YAML BEFORE touching the existing profile file on disk.
        let fetched = self
            .subscription_fetcher
            .fetch_with_options(&url, &fetch_options)
            .await?;
        validate_profile_yaml(&fetched.raw_yaml)?;

        self.config_manager
            .write_profile_yaml(&profile.file_name, &fetched.raw_yaml)?;

        let now = now_unix_secs();
        let usage_record = if let Some(usage) = fetched.usage {
            let record = ProfileUsage {
                profile_id: profile.id.clone(),
                upload_bytes: usage.upload_bytes,
                download_bytes: usage.download_bytes,
                total_bytes: usage.total_bytes,
                expire_unix_secs: usage.expire_unix_secs,
                updated_at_unix_secs: now,
            };
            self.state_store.upsert_profile_usage(&record)?;
            record
        } else {
            self.state_store
                .touch_profile_updated_at(&profile.id, now)?
        };

        let is_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if is_active && self.supervisor.is_running() {
            let (_profile, committed) = self.compile_and_commit_profile(profile_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(profile_id).await;
            self.refresh_proxies_internal().await?;
        }

        refresh_guard.profile_id = None;
        self.snapshots.publish_profiles(|profiles| {
            profiles.refreshing_profile_ids.remove(profile_id);
            profiles
                .usages
                .insert(usage_record.profile_id.clone(), usage_record);
            if is_active {
                profiles.last_compile_diagnostic = None;
                profiles.last_compile_diagnostics.clear();
            }
        });

        Ok(profile)
    }

    async fn handle_refresh_all_profiles(&mut self) -> Result<BatchRefreshResult, CoreError> {
        let remote_ids: Vec<String> = self
            .syncable
            .profiles
            .iter()
            .filter(|entry| matches!(entry.source, ProfileSource::Remote { .. }))
            .map(|entry| entry.id.clone())
            .collect();

        let mut result = BatchRefreshResult::default();
        for id in remote_ids {
            match self.handle_refresh_profile(&id).await {
                Ok(_) => result.updated.push(id),
                Err(err) => result.failed.push((id, err.to_string())),
            }
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_update_profile_meta(
        &mut self,
        profile_id: &str,
        name: String,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
    ) -> Result<(), CoreError> {
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            return Err(CoreError::InvalidInput(
                "profile name must not be empty".into(),
            ));
        }

        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        entry.name = trimmed_name.clone();
        if let ProfileSource::Remote {
            url: cur_url,
            update_interval_mins: cur_interval,
            use_proxy: cur_use_proxy,
            user_agent: cur_ua,
            timeout_secs: cur_timeout,
        } = &mut entry.source
        {
            if let Some(new_url) = url {
                let trimmed = new_url.trim();
                let lower = trimmed.to_ascii_lowercase();
                if !((lower.starts_with("http://") && trimmed.len() > "http://".len())
                    || (lower.starts_with("https://") && trimmed.len() > "https://".len()))
                {
                    return Err(CoreError::InvalidInput(
                        "subscription URL must start with http:// or https://".into(),
                    ));
                }
                *cur_url = trimmed.to_owned();
            }
            *cur_interval = update_interval_mins.filter(|&mins| mins > 0);
            *cur_use_proxy = use_proxy;
            *cur_ua = user_agent
                .map(|ua| ua.trim().to_owned())
                .filter(|ua| !ua.is_empty());
            *cur_timeout = timeout_secs;
        }

        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        if self.syncable.active_profile_id.as_deref() == Some(profile_id) {
            self.snapshots.publish_runtime(|runtime| {
                runtime.active_profile_name = Some(trimmed_name);
            });
        }

        Ok(())
    }

    fn handle_read_override_content(&self, target: &OverrideTarget) -> Result<String, CoreError> {
        match target {
            OverrideTarget::ActiveRuntimeYaml => {
                Ok(self.config_manager.read_active_yaml()?.unwrap_or_default())
            }
            OverrideTarget::ProfileRaw(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                Ok(self.config_manager.read_profile_yaml(&profile.file_name)?)
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                match profile.merge_file_name.as_deref() {
                    Some(file) => {
                        Ok(read_optional_override(&self.config_manager, file)?.unwrap_or_default())
                    }
                    None => Ok(String::new()),
                }
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                match profile.script_file_name.as_deref() {
                    Some(file) => {
                        Ok(read_optional_override(&self.config_manager, file)?.unwrap_or_default())
                    }
                    None => Ok(String::new()),
                }
            }
            OverrideTarget::GlobalMerge => Ok(read_optional_override(
                &self.config_manager,
                ConfigManager::GLOBAL_MERGE_FILE,
            )?
            .unwrap_or_default()),
            OverrideTarget::GlobalScript => Ok(read_optional_override(
                &self.config_manager,
                ConfigManager::GLOBAL_SCRIPT_FILE,
            )?
            .unwrap_or_default()),
        }
    }

    fn handle_resolve_override_file_path(
        &mut self,
        target: &OverrideTarget,
    ) -> Result<PathBuf, CoreError> {
        match target {
            OverrideTarget::ActiveRuntimeYaml => Ok(self.config_manager.active_yaml_path()),
            OverrideTarget::ProfileRaw(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                Ok(self.config_manager.profile_file_path(&profile.file_name)?)
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let file_name = self.ensure_profile_merge_file_name(profile_id)?;
                let path = self.config_manager.override_file_path(&file_name)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let file_name = self.ensure_profile_script_file_name(profile_id)?;
                let path = self.config_manager.override_file_path(&file_name)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::GlobalMerge => {
                let path = self
                    .config_manager
                    .override_file_path(ConfigManager::GLOBAL_MERGE_FILE)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::GlobalScript => {
                let path = self
                    .config_manager
                    .override_file_path(ConfigManager::GLOBAL_SCRIPT_FILE)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
        }
    }

    async fn handle_save_override_content(
        &mut self,
        target: OverrideTarget,
        content: String,
    ) -> Result<OverrideCompileReport, CoreError> {
        if matches!(target, OverrideTarget::ActiveRuntimeYaml) {
            return Err(CoreError::InvalidInput(
                "active runtime YAML is read-only and cannot be saved directly".into(),
            ));
        }

        let affected_profile_id = match &target {
            OverrideTarget::ProfileRaw(profile_id) => {
                let file_name = self.find_profile(profile_id)?.file_name.clone();
                self.config_manager
                    .write_profile_yaml(&file_name, &content)?;
                Some(profile_id.clone())
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let file_name = self.ensure_profile_merge_file_name(profile_id)?;
                self.config_manager
                    .write_override_file(&file_name, &content)?;
                Some(profile_id.clone())
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let file_name = self.ensure_profile_script_file_name(profile_id)?;
                self.config_manager
                    .write_override_file(&file_name, &content)?;
                Some(profile_id.clone())
            }
            OverrideTarget::GlobalMerge => {
                self.config_manager
                    .write_override_file(ConfigManager::GLOBAL_MERGE_FILE, &content)?;
                self.syncable.active_profile_id.clone()
            }
            OverrideTarget::GlobalScript => {
                self.config_manager
                    .write_override_file(ConfigManager::GLOBAL_SCRIPT_FILE, &content)?;
                self.syncable.active_profile_id.clone()
            }
            OverrideTarget::ActiveRuntimeYaml => unreachable!("checked above"),
        };

        let Some(compile_profile_id) = affected_profile_id else {
            // No active profile yet: validate global override against a minimal stub document.
            let mut ctx = CompileContext {
                profile_name: "global-preview".into(),
                profile_merge_yaml: None,
                profile_script: None,
                global_merge_yaml: matches!(target, OverrideTarget::GlobalMerge)
                    .then_some(content.clone()),
                global_script: matches!(target, OverrideTarget::GlobalScript).then_some(content),
                quick_rules: self.syncable.quick_rules.clone(),
                runtime: self.build_runtime_injection_config(),
            };
            if matches!(target, OverrideTarget::GlobalMerge) && self.syncable.global_script_enabled
            {
                ctx.global_script = read_optional_override(
                    &self.config_manager,
                    ConfigManager::GLOBAL_SCRIPT_FILE,
                )?;
            }
            if matches!(target, OverrideTarget::GlobalScript) && self.syncable.global_merge_enabled
            {
                ctx.global_merge_yaml =
                    read_optional_override(&self.config_manager, ConfigManager::GLOBAL_MERGE_FILE)?;
            }
            let report = self
                .run_compile_report_blocking("rules:\n  - MATCH,DIRECT\n".to_owned(), ctx)
                .await?;
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
            return Ok(OverrideCompileReport {
                valid: report.diagnostics.is_empty(),
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: report.yaml,
            });
        };

        let (_profile, raw_yaml, mut ctx) = self.build_compile_inputs(&compile_profile_id)?;
        let is_active =
            self.syncable.active_profile_id.as_deref() == Some(compile_profile_id.as_str());
        let affects_active_runtime = is_active
            && match &target {
                OverrideTarget::GlobalMerge => self.syncable.global_merge_enabled,
                OverrideTarget::GlobalScript => self.syncable.global_script_enabled,
                _ => true,
            };

        // Ensure syntax/runtime validation still runs when saving a disabled global override.
        if matches!(target, OverrideTarget::GlobalMerge) && ctx.global_merge_yaml.is_none() {
            ctx.global_merge_yaml = Some(content);
        } else if matches!(target, OverrideTarget::GlobalScript) && ctx.global_script.is_none() {
            ctx.global_script = Some(content);
        }

        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
            return Ok(OverrideCompileReport {
                valid: false,
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: None,
            });
        }

        let compiled_yaml = report.yaml.unwrap_or_default();
        if affects_active_runtime {
            let runtime_dir = self.config_manager.runtime_dir();
            let kernel = Arc::clone(&self.kernel);
            match CompilerPipeline::commit_yaml(
                compiled_yaml.clone(),
                report.logs.clone(),
                &runtime_dir,
                |candidate| {
                    let candidate_path = candidate.to_path_buf();
                    async move { kernel.validate_config(&candidate_path).await }
                },
            )
            .await
            {
                Ok(committed) => {
                    self.publish_compile_report_to_profiles(&[], &committed.logs);
                    if self.supervisor.is_running() {
                        self.kernel.reload_config(&committed.active_path).await?;
                        self.apply_saved_selections(&compile_profile_id).await;
                        self.refresh_proxies_internal().await?;
                    }
                    Ok(OverrideCompileReport {
                        valid: true,
                        diagnostics: Vec::new(),
                        logs: committed.logs,
                        compiled_yaml: Some(committed.yaml),
                    })
                }
                Err(diag) => {
                    let diags = vec![diag];
                    self.publish_compile_report_to_profiles(&diags, &report.logs);
                    Ok(OverrideCompileReport {
                        valid: false,
                        diagnostics: diags,
                        logs: report.logs,
                        compiled_yaml: None,
                    })
                }
            }
        } else {
            match self.run_preflight_dry_run(&compiled_yaml).await {
                Ok(()) => {
                    self.publish_compile_report_to_profiles(&[], &report.logs);
                    Ok(OverrideCompileReport {
                        valid: true,
                        diagnostics: Vec::new(),
                        logs: report.logs,
                        compiled_yaml: Some(compiled_yaml),
                    })
                }
                Err(diags) => {
                    self.publish_compile_report_to_profiles(&diags, &report.logs);
                    Ok(OverrideCompileReport {
                        valid: false,
                        diagnostics: diags,
                        logs: report.logs,
                        compiled_yaml: None,
                    })
                }
            }
        }
    }

    async fn handle_preview_compile(
        &mut self,
        profile_id: Option<String>,
        draft: Option<(OverrideTarget, String)>,
    ) -> Result<OverrideCompileReport, CoreError> {
        if let Some((OverrideTarget::ActiveRuntimeYaml, _)) = &draft {
            return Err(CoreError::InvalidInput(
                "active runtime YAML cannot be supplied as a preview draft".into(),
            ));
        }

        let resolved_profile_id = profile_id
            .or_else(|| match &draft {
                Some((
                    OverrideTarget::ProfileRaw(id)
                    | OverrideTarget::ProfileMerge(id)
                    | OverrideTarget::ProfileScript(id),
                    _,
                )) => Some(id.clone()),
                _ => None,
            })
            .or_else(|| self.syncable.active_profile_id.clone());

        let (mut raw_yaml, mut ctx) = match resolved_profile_id {
            Some(id) => {
                let (_profile, raw, ctx) = self.build_compile_inputs(&id)?;
                (raw, ctx)
            }
            None => (
                "rules:\n  - MATCH,DIRECT\n".to_owned(),
                CompileContext {
                    profile_name: "preview".into(),
                    profile_merge_yaml: None,
                    profile_script: None,
                    global_merge_yaml: if self.syncable.global_merge_enabled {
                        read_optional_override(
                            &self.config_manager,
                            ConfigManager::GLOBAL_MERGE_FILE,
                        )?
                    } else {
                        None
                    },
                    global_script: if self.syncable.global_script_enabled {
                        read_optional_override(
                            &self.config_manager,
                            ConfigManager::GLOBAL_SCRIPT_FILE,
                        )?
                    } else {
                        None
                    },
                    quick_rules: self.syncable.quick_rules.clone(),
                    runtime: self.build_runtime_injection_config(),
                },
            ),
        };

        if let Some((target, content)) = draft {
            match target {
                OverrideTarget::ProfileRaw(_) => raw_yaml = content,
                OverrideTarget::ProfileMerge(_) => ctx.profile_merge_yaml = Some(content),
                OverrideTarget::ProfileScript(_) => ctx.profile_script = Some(content),
                OverrideTarget::GlobalMerge => ctx.global_merge_yaml = Some(content),
                OverrideTarget::GlobalScript => ctx.global_script = Some(content),
                OverrideTarget::ActiveRuntimeYaml => unreachable!("checked above"),
            }
        }

        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        if !report.diagnostics.is_empty() {
            return Ok(OverrideCompileReport {
                valid: false,
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: None,
            });
        }

        let compiled_yaml = report.yaml.unwrap_or_default();
        match self.run_preflight_dry_run(&compiled_yaml).await {
            Ok(()) => Ok(OverrideCompileReport {
                valid: true,
                diagnostics: Vec::new(),
                logs: report.logs,
                compiled_yaml: Some(compiled_yaml),
            }),
            Err(diags) => Ok(OverrideCompileReport {
                valid: false,
                diagnostics: diags,
                logs: report.logs,
                compiled_yaml: None,
            }),
        }
    }

    async fn handle_set_global_overrides_enabled(
        &mut self,
        merge_enabled: Option<bool>,
        script_enabled: Option<bool>,
    ) -> Result<(), CoreError> {
        if let Some(enabled) = merge_enabled {
            self.syncable.global_merge_enabled = enabled;
        }
        if let Some(enabled) = script_enabled {
            self.syncable.global_script_enabled = enabled;
        }
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.global_merge_enabled = self.syncable.global_merge_enabled;
            profiles.global_script_enabled = self.syncable.global_script_enabled;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.recompile_and_reload_if_active().await?;
        Ok(())
    }

    async fn handle_add_quick_rule(&mut self, rule: String) -> Result<(), CoreError> {
        let normalized = normalize_quick_rule(&rule).map_err(CoreError::InvalidInput)?;
        if !insert_quick_rule_dedup(&mut self.syncable.quick_rules, normalized) {
            return Ok(());
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.quick_rules = self.syncable.quick_rules.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.recompile_and_reload_if_active().await?;
        Ok(())
    }

    async fn handle_remove_quick_rule(&mut self, rule: String) -> Result<(), CoreError> {
        let trimmed = rule.trim();
        let before = self.syncable.quick_rules.len();
        self.syncable
            .quick_rules
            .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
        if self.syncable.quick_rules.len() == before {
            return Ok(());
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.quick_rules = self.syncable.quick_rules.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.recompile_and_reload_if_active().await?;
        Ok(())
    }

    async fn recompile_and_reload_if_active(&mut self) -> Result<(), CoreError> {
        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            if self.supervisor.is_running() {
                self.kernel.reload_config(&committed.active_path).await?;
                self.apply_saved_selections(&active_id).await;
                self.refresh_proxies_internal().await?;
            }
        }
        Ok(())
    }

    fn find_profile(&self, profile_id: &str) -> Result<&ProfileEntry, CoreError> {
        self.syncable
            .profiles
            .iter()
            .find(|entry| entry.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))
    }

    fn ensure_profile_merge_file_name(&mut self, profile_id: &str) -> Result<String, CoreError> {
        if let Some(existing) = self.find_profile(profile_id)?.merge_file_name.clone() {
            return Ok(existing);
        }
        let assigned = format!("{profile_id}.merge.yaml");
        let _ = self.config_manager.override_file_path(&assigned)?;
        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;
        entry.merge_file_name = Some(assigned.clone());
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(assigned)
    }

    fn ensure_profile_script_file_name(&mut self, profile_id: &str) -> Result<String, CoreError> {
        if let Some(existing) = self.find_profile(profile_id)?.script_file_name.clone() {
            return Ok(existing);
        }
        let assigned = format!("{profile_id}.script.js");
        let _ = self.config_manager.override_file_path(&assigned)?;
        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;
        entry.script_file_name = Some(assigned.clone());
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(assigned)
    }

    fn publish_compile_report_to_profiles(
        &self,
        diagnostics: &[CompileDiagnostic],
        logs: &[verve_compiler::StageLog],
    ) {
        self.snapshots.publish_profiles(|profiles| {
            profiles.last_compile_diagnostic = diagnostics.first().cloned();
            profiles.last_compile_diagnostics = diagnostics.to_vec();
            profiles.last_compile_logs = logs.to_vec();
        });
    }

    async fn handle_delete_profile(&mut self, profile_id: &str) -> Result<(), CoreError> {
        let index = self
            .syncable
            .profiles
            .iter()
            .position(|entry| entry.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;

        let was_active = self.syncable.active_profile_id.as_deref() == Some(profile_id);
        if was_active && self.supervisor.is_running() {
            self.handle_stop_kernel().await?;
        }

        let entry = self.syncable.profiles.remove(index);
        if was_active {
            self.syncable.active_profile_id = None;
            let active_yaml = self.config_manager.runtime_dir().join("active.yaml");
            let _ = std::fs::remove_file(active_yaml);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.remove_profile_files(&entry)?;
        self.state_store.remove_profile_metadata(profile_id)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.usages.remove(profile_id);
            profiles.active_profile_id = self.syncable.active_profile_id.clone();
            if was_active {
                profiles.last_compile_diagnostic = None;
                profiles.last_compile_diagnostics.clear();
                profiles.last_compile_logs.clear();
            }
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        if was_active {
            self.snapshots.publish_runtime(|runtime| {
                runtime.active_profile_id = None;
                runtime.active_profile_name = None;
            });
        }

        Ok(())
    }

    async fn handle_activate_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<CommittedConfig, CoreError> {
        let (profile, committed) = self.compile_and_commit_profile(profile_id).await?;

        self.syncable.active_profile_id = Some(profile.id.clone());
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_profiles(|profiles| {
            profiles.active_profile_id = Some(profile.id.clone());
            profiles.last_compile_diagnostic = None;
            profiles.last_compile_diagnostics.clear();
            profiles.last_compile_logs = committed.logs.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.active_profile_id = Some(profile.id.clone());
            runtime.active_profile_name = Some(profile.name.clone());
            runtime.mixed_port = self.syncable.mixed_port;
            runtime.proxy_mode = parse_proxy_mode(&self.syncable.proxy_mode);
            runtime.system_proxy_enabled = self.syncable.system_proxy_enabled;
            runtime.tun_enabled = self.syncable.tun_enabled;
            runtime.last_error = None;
        });

        if self.supervisor.is_running() {
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&profile.id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(committed)
    }

    fn build_compile_inputs(
        &self,
        profile_id: &str,
    ) -> Result<(ProfileEntry, String, CompileContext), CoreError> {
        let profile = self.find_profile(profile_id)?.clone();

        let raw_yaml = self.config_manager.read_profile_yaml(&profile.file_name)?;
        let profile_merge_yaml = profile
            .merge_file_name
            .as_deref()
            .map(|file| read_optional_override(&self.config_manager, file))
            .transpose()?
            .flatten();
        let profile_script = profile
            .script_file_name
            .as_deref()
            .map(|file| read_optional_override(&self.config_manager, file))
            .transpose()?
            .flatten();

        let global_merge_yaml = if self.syncable.global_merge_enabled {
            read_optional_override(&self.config_manager, ConfigManager::GLOBAL_MERGE_FILE)?
        } else {
            None
        };
        let global_script = if self.syncable.global_script_enabled {
            read_optional_override(&self.config_manager, ConfigManager::GLOBAL_SCRIPT_FILE)?
        } else {
            None
        };

        let ctx = CompileContext {
            profile_name: profile.name.clone(),
            profile_merge_yaml,
            profile_script,
            global_merge_yaml,
            global_script,
            quick_rules: self.syncable.quick_rules.clone(),
            runtime: self.build_runtime_injection_config(),
        };

        Ok((profile, raw_yaml, ctx))
    }

    async fn run_compile_report_blocking(
        &mut self,
        raw_yaml: String,
        ctx: CompileContext,
    ) -> Result<CompileReport, CoreError> {
        let compiler = Arc::clone(&self.compiler);
        tokio::task::spawn_blocking(move || compiler.compile_report(&raw_yaml, &ctx))
            .await
            .map_err(|err| {
                CoreError::Compile(CompileDiagnostic {
                    stage: "compile".into(),
                    line: None,
                    column: None,
                    message: format!("compile worker task failed: {err}"),
                })
            })
    }

    async fn run_preflight_dry_run(&mut self, yaml: &str) -> Result<(), Vec<CompileDiagnostic>> {
        if let Some(ref bin) = self.config.kernel_binary_path
            && !bin.is_file()
        {
            return Ok(());
        }

        let runtime_dir = self.config_manager.runtime_dir();
        if let Err(err) = std::fs::create_dir_all(&runtime_dir) {
            return Err(vec![CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: format!("failed to prepare runtime directory: {err}"),
            }]);
        }

        let mut candidate = match tempfile::NamedTempFile::new_in(&runtime_dir) {
            Ok(file) => file,
            Err(err) => {
                return Err(vec![CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to create preview candidate file: {err}"),
                }]);
            }
        };

        if let Err(err) = candidate.write_all(yaml.as_bytes()) {
            return Err(vec![CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: format!("failed to write preview candidate file: {err}"),
            }]);
        }
        if let Err(err) = candidate.as_file().sync_all() {
            return Err(vec![CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: format!("failed to flush preview candidate file: {err}"),
            }]);
        }

        let temp_path = candidate.into_temp_path();
        let res = self.kernel.validate_config(&temp_path).await;
        drop(temp_path);

        res.map_err(config_diagnostics_to_compile_diags)
    }

    async fn compile_and_commit_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<(ProfileEntry, CommittedConfig), CoreError> {
        let (profile, raw_yaml, ctx) = self.build_compile_inputs(profile_id)?;
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;

        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
            let first = report
                .diagnostics
                .into_iter()
                .next()
                .unwrap_or(CompileDiagnostic {
                    stage: "compile".into(),
                    line: None,
                    column: None,
                    message: "configuration compilation failed".into(),
                });
            return Err(CoreError::Compile(first));
        }

        let yaml = report.yaml.unwrap_or_default();
        let runtime_dir = self.config_manager.runtime_dir();
        let kernel = Arc::clone(&self.kernel);
        match CompilerPipeline::commit_yaml(yaml, report.logs.clone(), &runtime_dir, |candidate| {
            let candidate_path = candidate.to_path_buf();
            async move { kernel.validate_config(&candidate_path).await }
        })
        .await
        {
            Ok(committed) => {
                self.publish_compile_report_to_profiles(&[], &committed.logs);
                Ok((profile, committed))
            }
            Err(diag) => {
                self.publish_compile_report_to_profiles(std::slice::from_ref(&diag), &report.logs);
                Err(CoreError::Compile(diag))
            }
        }
    }

    async fn handle_start_kernel(&mut self) -> Result<u32, CoreError> {
        if let Some(pid) = self.supervisor.pid() {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning { pid }));
        }

        let local = self.config_manager.load_local()?;
        self.local = local.clone();
        self.sync_supervisor_kind(local.service_mode_enabled);

        let active_path = self.config_manager.runtime_dir().join("active.yaml");
        if !active_path.exists() {
            let active_id = self
                .syncable
                .active_profile_id
                .clone()
                .ok_or(CoreError::NoActiveProfile)?;
            self.handle_activate_profile(&active_id).await?;
        }

        let bin_path = self
            .resolve_kernel_binary()
            .ok_or(CoreError::KernelBinaryNotFound)?;

        if self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty()
        {
            self.kernel
                .set_secret(Some(self.syncable.external_controller.secret.clone()));
        }

        self.remove_stale_unix_socket();

        let runtime_dir = self.config_manager.runtime_dir();
        let pid = self
            .supervisor
            .start(&bin_path, &runtime_dir, &active_path)
            .await?;

        if let Err(err) = self.wait_for_control_plane().await {
            let _ = self.stop_supervisor_best_effort().await;
            self.remove_stale_unix_socket();
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_running = false;
                runtime.kernel_pid = None;
                runtime.kernel_version = None;
                runtime.kernel_started_at_unix_secs = None;
                runtime.last_error = Some(err.to_string());
            });
            return Err(err);
        }

        let kernel_version = self.kernel.fetch_version().await.ok().flatten();
        let started_at = now_unix_secs();

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            self.apply_saved_selections(&active_id).await;
        }
        self.refresh_proxies_internal().await?;

        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = true;
            runtime.kernel_pid = Some(pid);
            runtime.kernel_version = kernel_version;
            runtime.kernel_started_at_unix_secs = Some(started_at);
            runtime.control_endpoint = Some(self.config.control_endpoint.clone());
            runtime.last_error = None;
        });

        Ok(pid)
    }

    async fn handle_stop_kernel(&mut self) -> Result<(), CoreError> {
        self.stop_supervisor_checked().await?;
        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
        });
        Ok(())
    }

    async fn handle_restart_kernel(&mut self) -> Result<u32, CoreError> {
        if self.supervisor.is_running() {
            self.handle_stop_kernel().await?;
        }
        self.handle_start_kernel().await
    }

    async fn refresh_proxies_internal(&mut self) -> Result<ProxyTopology, CoreError> {
        let mut topology = self.kernel.fetch_proxies().await?;
        let delay_cache = self.state_store.get_delay_cache()?;
        overlay_cached_delays(&mut topology, &delay_cache);
        let providers = self.kernel.fetch_proxy_providers().await.ok();

        self.snapshots.publish_proxies(|proxies| {
            proxies.groups = topology.groups.clone();
            proxies.nodes = topology.nodes.clone();
            if let Some(providers) = providers {
                proxies.providers = providers;
            }
        });

        Ok(topology)
    }

    async fn handle_select_proxy(&mut self, group: &str, node: &str) -> Result<(), CoreError> {
        self.kernel.select_proxy(group, node).await?;
        if self.syncable.auto_close_connections {
            if let Err(err) = self.kernel.close_connection(None).await {
                tracing::warn!(
                    group = %group,
                    node = %node,
                    error = %err,
                    "auto-close connections after proxy switch failed"
                );
            } else {
                self.snapshots.publish_activity(|activity| {
                    activity.connections = Arc::new(Vec::new());
                });
            }
        }
        if let Some(active_id) = self.syncable.active_profile_id.as_deref() {
            self.state_store
                .set_proxy_selection(active_id, group, node)?;
        }
        self.refresh_proxies_internal().await?;
        Ok(())
    }

    async fn handle_unfix_proxy(&mut self, group: &str) -> Result<(), CoreError> {
        self.kernel.unfix_proxy(group).await?;
        if let Some(active_id) = self.syncable.active_profile_id.as_deref() {
            self.state_store.remove_proxy_selection(active_id, group)?;
        }
        self.refresh_proxies_internal().await?;
        Ok(())
    }

    fn handle_reorder_profiles(&mut self, ordered_ids: Vec<String>) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.reorder_profiles(&ordered_ids)?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    async fn handle_test_delay(
        &mut self,
        node: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<u16, CoreError> {
        let delay = self.kernel.test_delay(node, url, timeout).await?;
        self.state_store
            .set_delay_ms(node, delay, now_unix_secs())?;

        let mut topology = self.kernel.fetch_proxies().await?;
        let delay_cache = self.state_store.get_delay_cache()?;
        overlay_cached_delays(&mut topology, &delay_cache);
        if let Some(entry) = topology.nodes.get_mut(node) {
            entry.latest_delay_ms = Some(delay);
        }

        self.snapshots.publish_proxies(|proxies| {
            proxies.groups = topology.groups;
            proxies.nodes = topology.nodes;
        });

        Ok(delay)
    }

    async fn handle_test_group_delay(
        &mut self,
        group: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, Option<u16>>, CoreError> {
        let topology = self.kernel.fetch_proxies().await?;
        let target_group = topology
            .groups
            .iter()
            .find(|g| g.name == group)
            .ok_or_else(|| CoreError::InvalidInput(format!("proxy group `{group}` not found")))?;

        let group_names: HashSet<&str> = topology.groups.iter().map(|g| g.name.as_str()).collect();
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for member in &target_group.all {
            if is_builtin_proxy_name(member) || group_names.contains(member.as_str()) {
                continue;
            }
            if seen.insert(member.as_str()) {
                targets.push(member.clone());
            }
        }

        self.run_concurrent_delay_probes(topology, targets, url, timeout)
            .await
    }

    async fn handle_test_all_groups_delay(
        &mut self,
        url: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, Option<u16>>, CoreError> {
        let topology = self.kernel.fetch_proxies().await?;
        let group_names: HashSet<&str> = topology.groups.iter().map(|g| g.name.as_str()).collect();
        let mut seen = HashSet::new();
        let mut targets = Vec::new();

        for group in topology.groups.iter().filter(|g| !g.hidden) {
            for member in &group.all {
                if is_builtin_proxy_name(member) || group_names.contains(member.as_str()) {
                    continue;
                }
                if seen.insert(member.as_str()) {
                    targets.push(member.clone());
                }
            }
        }

        self.run_concurrent_delay_probes(topology, targets, url, timeout)
            .await
    }

    async fn run_concurrent_delay_probes(
        &mut self,
        mut topology: ProxyTopology,
        targets: Vec<String>,
        url: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, Option<u16>>, CoreError> {
        let kernel = Arc::clone(&self.kernel);
        let probe_url = url.to_owned();

        let measured: Vec<(String, Option<u16>)> = stream::iter(targets)
            .map(|node| {
                let kernel = Arc::clone(&kernel);
                let probe_url = probe_url.clone();
                async move {
                    let delay = kernel.test_delay(&node, &probe_url, timeout).await.ok();
                    (node, delay)
                }
            })
            .buffer_unordered(MAX_CONCURRENT_DELAY_TESTS)
            .collect()
            .await;

        let now = now_unix_secs();
        let mut results = BTreeMap::new();
        for (node, delay) in measured {
            if let Some(ms) = delay {
                self.state_store.set_delay_ms(&node, ms, now)?;
            }
            results.insert(node, delay);
        }

        let delay_cache = self.state_store.get_delay_cache()?;
        overlay_cached_delays(&mut topology, &delay_cache);
        for (node, delay) in &results {
            if let Some(entry) = topology.nodes.get_mut(node) {
                entry.latest_delay_ms = *delay;
            }
        }

        self.snapshots.publish_proxies(|proxies| {
            proxies.groups = topology.groups;
            proxies.nodes = topology.nodes;
        });

        Ok(results)
    }

    async fn handle_set_proxy_mode(&mut self, mode: ProxyMode) -> Result<(), CoreError> {
        self.syncable.proxy_mode = proxy_mode_to_str(mode).to_owned();
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = mode;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(())
    }

    fn handle_set_system_proxy(&mut self, enabled: bool) -> Result<(), CoreError> {
        if enabled {
            self.sysproxy_manager.enable(
                "127.0.0.1",
                self.syncable.mixed_port,
                &self.syncable.system_proxy_bypass,
            )?;
        } else {
            self.sysproxy_manager.disable()?;
        }

        self.syncable.system_proxy_enabled = enabled;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_runtime(|runtime| {
            runtime.system_proxy_enabled = enabled;
            runtime.last_error = None;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    async fn handle_set_tun_enabled(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.syncable.tun_enabled = enabled;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_runtime(|runtime| {
            runtime.tun_enabled = enabled;
            runtime.last_error = None;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            let local = self.config_manager.load_local()?;
            let want_service =
                local.service_mode_enabled && self.config.service_ipc_client.is_some();
            let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));

            if self.supervisor.is_running() {
                if want_service != is_service {
                    self.stop_supervisor_best_effort().await?;
                    self.remove_stale_unix_socket();
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.kernel_running = false;
                        runtime.kernel_pid = None;
                        runtime.kernel_version = None;
                        runtime.kernel_started_at_unix_secs = None;
                    });
                    self.sync_supervisor_kind(local.service_mode_enabled);
                    self.handle_start_kernel().await?;
                } else {
                    self.kernel.reload_config(&committed.active_path).await?;
                    self.apply_saved_selections(&active_id).await;
                    self.refresh_proxies_internal().await?;
                }
            } else {
                self.sync_supervisor_kind(local.service_mode_enabled);
            }
        }

        Ok(())
    }

    async fn handle_update_network_settings(
        &mut self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.mixed_port = mixed_port;
        candidate.allow_lan = allow_lan;
        candidate.ipv6 = ipv6;
        candidate.system_proxy_bypass = system_proxy_bypass
            .into_iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();
        candidate.normalize_and_validate()?;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.mixed_port = self.syncable.mixed_port;
        });

        if self.syncable.system_proxy_enabled {
            self.sysproxy_manager.enable(
                "127.0.0.1",
                self.syncable.mixed_port,
                &self.syncable.system_proxy_bypass,
            )?;
        }

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(())
    }

    async fn handle_update_tun_settings(
        &mut self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.tun = tun;
        candidate_syncable.normalize_and_validate()?;

        let mut candidate_local = self.local.clone();
        candidate_local.tun_interface_name = tun_interface_name;
        candidate_local.normalize_and_validate()?;

        self.syncable = candidate_syncable;
        self.local = candidate_local;
        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.save_local(&self.local)?;

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            settings.local = self.local.clone();
        });

        if self.syncable.tun_enabled
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(())
    }

    fn handle_set_theme_mode(&mut self, mode: String) -> Result<(), CoreError> {
        let normalized = mode.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "light" | "dark" | "system" => {}
            _ => {
                return Err(CoreError::Config(ConfigError::InvalidField {
                    field: "theme_mode",
                    value: mode,
                    reason: "expected one of \"light\", \"dark\", or \"system\"".into(),
                }));
            }
        }

        self.syncable.theme_mode = normalized;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn handle_set_theme_seed_color(&mut self, seed_argb: Option<u32>) -> Result<(), CoreError> {
        self.syncable.theme_seed_color = seed_argb;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn handle_set_locale(&mut self, locale: String) -> Result<(), CoreError> {
        let normalized = verve_config::normalize_locale(&locale)?;
        self.syncable.locale = normalized;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn handle_set_auto_launch(&mut self, enabled: bool) -> Result<(), CoreError> {
        let backend = match &self.auto_launch_backend {
            Some(backend) if self.has_custom_auto_launch_backend => Arc::clone(backend),
            _ => {
                let resolved = default_auto_launch_backend(self.local.silent_start)?;
                self.auto_launch_backend = Some(Arc::clone(&resolved));
                resolved
            }
        };
        backend.set_enabled(enabled)?;

        self.local.auto_launch = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    async fn handle_set_service_mode(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.service_mode_enabled = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });

        let want_service = enabled && self.config.service_ipc_client.is_some();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        if self.supervisor.is_running() {
            if want_service != is_service {
                self.handle_stop_kernel().await?;
                self.sync_supervisor_kind(enabled);
                self.handle_start_kernel().await?;
            }
        } else {
            self.sync_supervisor_kind(enabled);
        }

        Ok(())
    }

    async fn handle_service_action(
        &mut self,
        action: ServiceControlAction,
    ) -> Result<ServiceStatus, CoreError> {
        match action {
            ServiceControlAction::CheckStatus => {}
            ServiceControlAction::Install => {
                let mut trusted_dirs = Vec::new();
                if let Some(bin) = self.resolve_kernel_binary()
                    && let Some(parent) = bin.parent()
                {
                    trusted_dirs.push(parent.to_path_buf());
                }
                let root = self.config_manager.root_dir().to_path_buf();
                if !trusted_dirs.contains(&root) {
                    trusted_dirs.push(root);
                }
                self.service_control_backend
                    .install_service(&trusted_dirs)
                    .await?;
            }
            ServiceControlAction::Uninstall => {
                self.service_control_backend.uninstall_service().await?;
            }
        }

        let status = probe_service_status(self.config.service_ipc_client.clone()).await;
        self.snapshots.publish_runtime(|runtime| {
            runtime.service_status = status.clone();
        });
        Ok(status)
    }

    fn sync_supervisor_kind(&mut self, service_mode_enabled: bool) {
        if self.supervisor.is_running() {
            return;
        }
        let want_service = service_mode_enabled && self.config.service_ipc_client.is_some();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        if want_service == is_service {
            return;
        }

        self.supervisor = if want_service && let Some(ref client) = self.config.service_ipc_client {
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::clone(client),
                "mihomo",
                self.config.control_endpoint.as_str_lossy().into_owned(),
            ))
        } else {
            KernelSupervisor::Direct(DirectProcessSupervisor::new())
        };
    }

    async fn handle_refresh_rules(&mut self) -> Result<RuleSnapshot, CoreError> {
        let snapshot = self.kernel.fetch_rules().await?;
        self.snapshots.publish_activity(|activity| {
            activity.rules = Arc::new(snapshot.rules.clone());
            activity.rule_providers = Arc::new(snapshot.providers.clone());
        });
        Ok(snapshot)
    }

    async fn handle_close_connection(&mut self, id: Option<String>) -> Result<(), CoreError> {
        self.kernel.close_connection(id.as_deref()).await?;
        self.snapshots.publish_activity(|activity| match &id {
            Some(target_id) => {
                let filtered: Vec<_> = activity
                    .connections
                    .iter()
                    .filter(|conn| conn.id != *target_id)
                    .cloned()
                    .collect();
                activity.connections = Arc::new(filtered);
            }
            None => {
                activity.connections = Arc::new(Vec::new());
            }
        });
        Ok(())
    }

    fn handle_clear_logs(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.logs = Arc::new(VecDeque::new());
        });
    }

    fn handle_clear_closed_connections(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.closed_connections = Arc::new(VecDeque::new());
        });
    }

    async fn handle_export_logs_text(&mut self, output_path: PathBuf) -> Result<usize, CoreError> {
        let logs = Arc::clone(&self.snapshots.snapshot().activity.logs);
        tokio::task::spawn_blocking(move || write_logs_text_file(&logs, &output_path))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
    }

    async fn handle_refresh_proxy_providers(
        &mut self,
    ) -> Result<Vec<ProxyProviderInfo>, CoreError> {
        let providers = self.kernel.fetch_proxy_providers().await?;
        self.snapshots.publish_proxies(|proxies| {
            proxies.providers = providers.clone();
        });
        Ok(providers)
    }

    async fn handle_update_provider(
        &mut self,
        kind: ProviderKind,
        name: &str,
    ) -> Result<(), CoreError> {
        self.kernel.update_provider(kind, name).await?;
        match kind {
            ProviderKind::Rule => {
                let _ = self.handle_refresh_rules().await?;
            }
            ProviderKind::Proxy => {
                let _ = self.refresh_proxies_internal().await?;
            }
        }
        Ok(())
    }

    async fn handle_update_all_providers(&mut self, kind: ProviderKind) -> Result<(), CoreError> {
        let mut first_error: Option<CoreError> = None;
        match kind {
            ProviderKind::Rule => {
                let snapshot = self.kernel.fetch_rules().await?;
                for provider in &snapshot.providers {
                    if let Err(err) = self
                        .kernel
                        .update_provider(ProviderKind::Rule, &provider.name)
                        .await
                        && first_error.is_none()
                    {
                        first_error = Some(CoreError::Kernel(err));
                    }
                }
                let _ = self.handle_refresh_rules().await?;
            }
            ProviderKind::Proxy => {
                let providers = self.kernel.fetch_proxy_providers().await?;
                for provider in &providers {
                    if let Err(err) = self
                        .kernel
                        .update_provider(ProviderKind::Proxy, &provider.name)
                        .await
                        && first_error.is_none()
                    {
                        first_error = Some(CoreError::Kernel(err));
                    }
                }
                let _ = self.refresh_proxies_internal().await?;
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    async fn handle_health_check_proxy_provider(
        &mut self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<(), CoreError> {
        self.kernel
            .health_check_proxy_provider(name, url, timeout)
            .await?;
        self.refresh_proxies_internal().await?;
        Ok(())
    }

    fn check_due_log_cleanup(&mut self) {
        let days = self.syncable.log_retention_days;
        if days == 0 {
            return;
        }
        let now = now_unix_secs();
        let should_run = match self.last_log_cleanup_unix_secs {
            Some(last) => now.saturating_sub(last) >= 86_400,
            None => true,
        };
        if !should_run {
            return;
        }
        self.last_log_cleanup_unix_secs = Some(now);
        let manager = self.config_manager.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(err) = manager.cleanup_expired_logs(days) {
                tracing::warn!(error = %err, "scheduled log cleanup failed");
            }
        });
    }

    async fn check_due_webdav_sync(&mut self) {
        if !self.local.webdav.enabled {
            return;
        }
        let Some(mins) = self.local.webdav.auto_sync_interval_mins else {
            return;
        };
        if mins == 0 || self.local.webdav.backup_passphrase.is_empty() {
            return;
        }
        let now = now_unix_secs();
        let interval_secs = i64::from(mins).saturating_mul(60);
        let due = match self.last_webdav_sync_unix_secs {
            Some(last) => now.saturating_sub(last) >= interval_secs,
            None => true,
        };
        if !due {
            return;
        }
        self.last_webdav_sync_unix_secs = Some(now);
        if let Err(err) = self.handle_webdav_backup_now(None).await {
            tracing::warn!(error = %err, "scheduled WebDAV auto-backup failed");
        }
    }

    async fn handle_update_kernel_settings(
        &mut self,
        log_level: String,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: String,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_level = log_level;
        candidate.unified_delay = unified_delay;
        candidate.auto_close_connections = auto_close_connections;
        candidate.default_delay_test_url = default_delay_test_url;
        candidate.default_delay_test_timeout_ms = default_delay_test_timeout_ms;
        candidate.normalize_and_validate()?;

        let requires_reload = candidate.log_level != self.syncable.log_level
            || candidate.unified_delay != self.syncable.unified_delay;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if requires_reload
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(())
    }

    async fn handle_update_dns_settings(&mut self, dns: DnsConfig) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.dns = dns;
        candidate.normalize_and_validate()?;

        // Validate raw DNS YAML eagerly so invalid YAML is rejected before persisting.
        if candidate.dns.enabled && candidate.dns.mode == "yaml" {
            let stripped = candidate
                .dns
                .raw_yaml
                .strip_prefix('\u{feff}')
                .unwrap_or(&candidate.dns.raw_yaml);
            let parsed: serde_json::Value = serde_yaml_ng::from_str(stripped).map_err(|err| {
                let loc = err.location();
                CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: loc.as_ref().map(serde_yaml_ng::Location::line),
                    column: loc.as_ref().map(serde_yaml_ng::Location::column),
                    message: format!("invalid DNS override YAML: {err}"),
                })
            })?;
            if !parsed.is_object() {
                return Err(CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: Some(1),
                    column: Some(1),
                    message: "DNS raw YAML override must be a YAML mapping".into(),
                }));
            }
        }

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        }

        Ok(())
    }

    async fn handle_update_geodata(&mut self) -> Result<(), CoreError> {
        self.kernel.update_geodata().await?;
        Ok(())
    }

    fn handle_set_silent_start(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.silent_start = enabled;
        self.config_manager.save_local(&self.local)?;

        // Refresh OS auto-launch registration args (`--silent`) when auto-launch is enabled.
        if self.local.auto_launch && !self.has_custom_auto_launch_backend {
            let resolved = default_auto_launch_backend(enabled)?;
            resolved.set_enabled(true)?;
            self.auto_launch_backend = Some(resolved);
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_log_retention_days(&mut self, days: u32) -> Result<usize, CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_retention_days = days;
        candidate.normalize_and_validate()?;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        let deleted = self.config_manager.cleanup_expired_logs(days)?;
        self.last_log_cleanup_unix_secs = Some(now_unix_secs());
        Ok(deleted)
    }

    fn handle_cleanup_logs_now(&mut self) -> Result<usize, CoreError> {
        let deleted = self
            .config_manager
            .cleanup_expired_logs(self.syncable.log_retention_days)?;
        self.last_log_cleanup_unix_secs = Some(now_unix_secs());
        Ok(deleted)
    }

    async fn handle_export_local_backup(
        &mut self,
        dest_path: PathBuf,
        passphrase: String,
    ) -> Result<BackupMeta, CoreError> {
        let manager = self.config_manager.clone();
        let meta = tokio::task::spawn_blocking(move || {
            export_encrypted_archive_to_file(&manager, &passphrase, &dest_path)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        Ok(meta)
    }

    async fn handle_restore_local_backup(
        &mut self,
        src_path: PathBuf,
        passphrase: String,
    ) -> Result<(), CoreError> {
        let manager = self.config_manager.clone();
        let restored = tokio::task::spawn_blocking(move || {
            restore_encrypted_archive_from_file(&manager, &passphrase, &src_path)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        self.apply_restored_syncable(restored).await
    }

    fn handle_update_webdav_settings(&mut self, webdav: WebDavConfig) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.webdav = webdav;
        candidate.normalize_and_validate()?;

        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    async fn handle_test_webdav_connection(
        &mut self,
        mut webdav: WebDavConfig,
    ) -> Result<(), CoreError> {
        webdav.normalize_and_validate()?;
        if let Some(ref custom) = self.backup_backend {
            let _ = custom.list_snapshots_boxed().await?;
            return Ok(());
        }
        let backend = build_webdav_backend(&webdav)?;
        backend.test_connection().await?;
        Ok(())
    }

    async fn handle_webdav_backup_now(
        &mut self,
        passphrase: Option<String>,
    ) -> Result<BackupMeta, CoreError> {
        let resolved_pass =
            resolve_backup_passphrase(passphrase.as_deref(), &self.local.webdav.backup_passphrase)?;
        let backend = self.resolve_backup_backend()?;
        let manager = self.config_manager.clone();
        let (archive, meta) =
            tokio::task::spawn_blocking(move || create_encrypted_archive(&manager, &resolved_pass))
                .await
                .map_err(|_| CoreError::ChannelClosed)??;

        backend.push_snapshot_boxed(&archive, &meta).await?;
        self.last_webdav_sync_unix_secs = Some(now_unix_secs());
        Ok(meta)
    }

    async fn handle_webdav_list_snapshots(&mut self) -> Result<Vec<BackupMeta>, CoreError> {
        let backend = self.resolve_backup_backend()?;
        let snapshots = backend.list_snapshots_boxed().await?;
        Ok(snapshots)
    }

    async fn handle_webdav_restore_snapshot(
        &mut self,
        id: String,
        passphrase: Option<String>,
    ) -> Result<(), CoreError> {
        let resolved_pass =
            resolve_backup_passphrase(passphrase.as_deref(), &self.local.webdav.backup_passphrase)?;
        let backend = self.resolve_backup_backend()?;
        let archive = backend.pull_snapshot_boxed(&id).await?;
        let manager = self.config_manager.clone();
        let restored = tokio::task::spawn_blocking(move || {
            restore_encrypted_archive(&manager, &archive, &resolved_pass)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        self.apply_restored_syncable(restored).await
    }

    async fn handle_webdav_delete_snapshot(&mut self, id: String) -> Result<(), CoreError> {
        let backend = self.resolve_backup_backend()?;
        backend.delete_snapshot_boxed(&id).await?;
        Ok(())
    }

    fn handle_get_app_directories(&self) -> AppDirectories {
        AppDirectories {
            data_dir: self.config_manager.root_dir().to_path_buf(),
            logs_dir: self.config_manager.logs_dir(),
            runtime_dir: self.config_manager.runtime_dir(),
            profiles_dir: self.config_manager.profiles_dir(),
            overrides_dir: self.config_manager.overrides_dir(),
            backups_dir: self.config_manager.backups_dir(),
        }
    }

    async fn handle_check_for_updates(&mut self) -> Result<UpdateCheckResult, CoreError> {
        self.update_checker
            .check_latest(env!("CARGO_PKG_VERSION"))
            .await
    }

    async fn handle_reset_default_settings(
        &mut self,
        preserve_profiles: bool,
    ) -> Result<(), CoreError> {
        let mut next = SyncableConfig::default();
        if preserve_profiles {
            next.profiles = self.syncable.profiles.clone();
            next.active_profile_id = self.syncable.active_profile_id.clone();
        } else {
            let old_profiles = self.syncable.profiles.clone();
            for entry in &old_profiles {
                let _ = self.config_manager.remove_profile_files(entry);
                let _ = self.state_store.remove_profile_metadata(&entry.id);
            }
            if self.supervisor.is_running() {
                let _ = self.handle_stop_kernel().await;
            }
        }

        if self.syncable.system_proxy_enabled {
            let _ = self.sysproxy_manager.disable();
        }

        self.config_manager.save_syncable(&next)?;
        self.apply_restored_syncable(next).await
    }

    fn resolve_backup_backend(&self) -> Result<Arc<dyn DynBackupBackend>, CoreError> {
        if let Some(ref custom) = self.backup_backend {
            return Ok(Arc::clone(custom));
        }
        let backend = build_webdav_backend(&self.local.webdav)?;
        Ok(Arc::new(backend))
    }

    async fn apply_restored_syncable(&mut self, restored: SyncableConfig) -> Result<(), CoreError> {
        self.syncable = restored;

        // Reconcile OS system proxy with restored config.
        if self.syncable.system_proxy_enabled {
            if let Err(err) = self.sysproxy_manager.enable(
                "127.0.0.1",
                self.syncable.mixed_port,
                &self.syncable.system_proxy_bypass,
            ) {
                tracing::warn!(error = %err, "failed to re-apply system proxy after config restore");
            }
        } else if self.sysproxy_manager.marker_path().exists() {
            let _ = self.sysproxy_manager.disable();
        }

        let active_profile_name =
            self.syncable
                .active_profile_id
                .as_deref()
                .and_then(|active_id| {
                    self.syncable
                        .profiles
                        .iter()
                        .find(|entry| entry.id == active_id)
                        .map(|entry| entry.name.clone())
                });

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
            profiles.active_profile_id = self.syncable.active_profile_id.clone();
            profiles.global_merge_enabled = self.syncable.global_merge_enabled;
            profiles.global_script_enabled = self.syncable.global_script_enabled;
            profiles.quick_rules = self.syncable.quick_rules.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = parse_proxy_mode(&self.syncable.proxy_mode);
            runtime.mixed_port = self.syncable.mixed_port;
            runtime.system_proxy_enabled = self.syncable.system_proxy_enabled;
            runtime.tun_enabled = self.syncable.tun_enabled;
            runtime.active_profile_id = self.syncable.active_profile_id.clone();
            runtime.active_profile_name = active_profile_name;
        });

        let new_secret = (self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty())
        .then(|| self.syncable.external_controller.secret.clone());

        if let Err(err) = self.sync_hotkeys_with_os() {
            tracing::warn!(error = %err, "failed to re-sync global hotkeys after config restore");
        }

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && self.syncable.profiles.iter().any(|p| p.id == active_id)
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            self.kernel.reload_config(&committed.active_path).await?;
            self.kernel.set_secret(new_secret);
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        } else {
            self.kernel.set_secret(new_secret);
        }

        Ok(())
    }

    fn handle_lookup_exit_ip(
        &self,
        reply: Option<oneshot::Sender<Result<crate::exit_ip::ExitIpInfo, CoreError>>>,
    ) {
        let proxy_port = if self.supervisor.is_running()
            && parse_proxy_mode(&self.syncable.proxy_mode) != ProxyMode::Direct
        {
            Some(self.syncable.mixed_port)
        } else {
            None
        };
        let lookup = Arc::clone(&self.exit_ip_lookup);
        tokio::spawn(async move {
            let res = lookup.lookup(proxy_port).await;
            send_reply("lookup_exit_ip", reply, res);
        });
    }

    async fn handle_update_external_controller_settings(
        &mut self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.external_controller = config;
        candidate.normalize_and_validate()?;

        let new_secret = (candidate.external_controller.enabled
            && !candidate.external_controller.secret.is_empty())
        .then(|| candidate.external_controller.secret.clone());

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            // Reload authenticates against the currently loaded secret, then Mihomo switches
            // to the newly loaded secret immediately after reload succeeds.
            self.kernel.reload_config(&committed.active_path).await?;
            self.kernel.set_secret(new_secret);
            self.apply_saved_selections(&active_id).await;
            self.refresh_proxies_internal().await?;
        } else {
            self.kernel.set_secret(new_secret);
        }

        Ok(())
    }

    fn handle_update_hotkeys(
        &mut self,
        hotkeys: HotkeysConfig,
    ) -> Result<HotkeySyncReport, CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.hotkeys = hotkeys;
        candidate.normalize_and_validate()?;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.sync_hotkeys_with_os()
    }

    fn sync_hotkeys_with_os(&mut self) -> Result<HotkeySyncReport, CoreError> {
        if !self.syncable.hotkeys.enabled {
            if let Some(ref mgr) = self.hotkey_manager {
                return Ok(mgr.sync_bindings(&BTreeMap::new())?);
            }
            return Ok(HotkeySyncReport::default());
        }

        let desired = parse_hotkeys_map(&self.syncable.hotkeys)?;
        if self.hotkey_manager.is_none() {
            let Some(ref bus) = self.os_events else {
                return Ok(HotkeySyncReport::default());
            };
            self.hotkey_manager = Some(GlobalHotkeyManager::new(bus.clone())?);
        }

        match self.hotkey_manager {
            Some(ref mgr) => Ok(mgr.sync_bindings(&desired)?),
            None => Ok(HotkeySyncReport::default()),
        }
    }

    async fn handle_hotkey_triggered(&mut self, action: HotkeyAction) {
        match action {
            HotkeyAction::ToggleWindow => {
                // Handled directly by the desktop shell (`verve-app`) subscribing to `os_events`.
            }
            HotkeyAction::ToggleSystemProxy => {
                let target = !self.syncable.system_proxy_enabled;
                if let Err(err) = self.handle_set_system_proxy(target) {
                    tracing::warn!(error = %err, target, "hotkey ToggleSystemProxy failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
            HotkeyAction::ToggleTun => {
                let target = !self.syncable.tun_enabled;
                if let Err(err) = self.handle_set_tun_enabled(target).await {
                    tracing::warn!(error = %err, target, "hotkey ToggleTun failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
            HotkeyAction::CycleProxyMode => {
                let next_mode = match parse_proxy_mode(&self.syncable.proxy_mode) {
                    ProxyMode::Rule => ProxyMode::Global,
                    ProxyMode::Global => ProxyMode::Direct,
                    ProxyMode::Direct => ProxyMode::Rule,
                };
                if let Err(err) = self.handle_set_proxy_mode(next_mode).await {
                    tracing::warn!(error = %err, ?next_mode, "hotkey CycleProxyMode failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
            HotkeyAction::RestartKernel => {
                if let Err(err) = self.handle_restart_kernel().await {
                    tracing::warn!(error = %err, "hotkey RestartKernel failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
        }
    }

    fn handle_set_confirm_on_exit(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.syncable.confirm_on_exit = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn capture_diagnostic_input(&self) -> DiagnosticBuildInput {
        let snap = self.snapshots.snapshot();
        DiagnosticBuildInput {
            syncable: self.syncable.clone(),
            local: self.local.clone(),
            runtime_dir: self.config_manager.runtime_dir(),
            logs_dir: self.config_manager.logs_dir(),
            kernel_running: snap.runtime.kernel_running,
            kernel_version: snap.runtime.kernel_version.clone(),
            proxy_mode: snap.runtime.proxy_mode,
            mixed_port: snap.runtime.mixed_port,
            system_proxy_enabled: snap.runtime.system_proxy_enabled,
            tun_enabled: snap.runtime.tun_enabled,
            service_status: snap.runtime.service_status.clone(),
            active_profile_id: snap.runtime.active_profile_id.clone(),
            active_profile_name: snap.runtime.active_profile_name.clone(),
            has_control_endpoint: snap.runtime.control_endpoint.is_some(),
            active_connections_count: snap.activity.connections.len(),
            closed_connections_count: snap.activity.closed_connections.len(),
            rules_count: snap.activity.rules.len(),
            logs: (*snap.activity.logs).clone(),
        }
    }

    async fn handle_build_diagnostic_preview(&mut self) -> Result<DiagnosticPreview, CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || build_diagnostic_preview(input))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
    }

    async fn handle_export_diagnostic_bundle(
        &mut self,
        output_path: PathBuf,
    ) -> Result<(), CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || {
            let preview = build_diagnostic_preview(input)?;
            write_diagnostic_bundle_zip(&preview, &output_path)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
    }

    fn handle_trim_idle_memory(&self) -> bool {
        let snap = self.snapshots.snapshot();
        if !snap.activity.connections.is_empty() || !snap.activity.rules.is_empty() {
            self.snapshots.publish_activity(|activity| {
                if !activity.connections.is_empty() {
                    activity.connections = Arc::new(Vec::new());
                }
                if !activity.rules.is_empty() {
                    activity.rules = Arc::new(Vec::new());
                }
            });
        }
        trim_process_working_set()
    }

    async fn handle_shutdown(&mut self) -> Result<(), CoreError> {
        if let Some(ref mgr) = self.hotkey_manager {
            mgr.shutdown();
        }
        self.telemetry.shutdown().await;
        if self.syncable.system_proxy_enabled || self.sysproxy_manager.marker_path().exists() {
            if let Err(err) = self.sysproxy_manager.disable() {
                tracing::warn!(error = %err, "failed to disable system proxy during shutdown");
            }
            if self.syncable.system_proxy_enabled {
                self.syncable.system_proxy_enabled = false;
                if let Err(err) = self.config_manager.save_syncable(&self.syncable) {
                    tracing::warn!(error = %err, "failed to persist system proxy reset during shutdown");
                }
            }
        }
        let stop_res = self.stop_supervisor_best_effort().await;
        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
        });
        stop_res
    }

    async fn wait_for_control_plane(&mut self) -> Result<ProxyTopology, CoreError> {
        let deadline = tokio::time::Instant::now() + self.config.startup_timeout;
        let mut backoff = Duration::from_millis(25);

        loop {
            if !self.supervisor.is_running() {
                let stderr = self.supervisor.stderr_tail(10);
                let detail = if stderr.is_empty() {
                    "kernel process exited unexpectedly during startup".to_owned()
                } else {
                    format!(
                        "kernel process exited during startup: {}",
                        stderr.join(" | ")
                    )
                };
                return Err(CoreError::Kernel(KernelError::Protocol(detail)));
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(CoreError::Kernel(KernelError::Timeout));
            }
            let remaining = deadline - now;

            match tokio::time::timeout(remaining, self.kernel.fetch_proxies()).await {
                Ok(Ok(topology)) => return Ok(topology),
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "kernel control plane not ready yet");
                }
                Err(_) => {
                    return Err(CoreError::Kernel(KernelError::Timeout));
                }
            }

            let now_after = tokio::time::Instant::now();
            if now_after >= deadline {
                return Err(CoreError::Kernel(KernelError::Timeout));
            }
            let sleep_for = backoff.min(deadline - now_after);
            tokio::time::sleep(sleep_for).await;
            backoff = (backoff * 2).min(Duration::from_millis(150));
        }
    }

    async fn apply_saved_selections(&mut self, profile_id: &str) {
        let selections = match self.state_store.get_proxy_selections(profile_id) {
            Ok(selections) => selections,
            Err(err) => {
                tracing::warn!(profile_id, error = %err, "failed to load saved proxy selections");
                return;
            }
        };

        for (group, node) in selections {
            if let Err(err) = self.kernel.select_proxy(&group, &node).await {
                tracing::warn!(
                    profile_id,
                    group = %group,
                    node = %node,
                    error = %err,
                    "failed to restore saved proxy selection"
                );
            }
        }
    }

    fn resolve_kernel_binary(&self) -> Option<PathBuf> {
        if let Some(ref explicit) = self.config.kernel_binary_path
            && explicit.is_file()
        {
            return Some(explicit.clone());
        }
        discover_mihomo_binary(self.local.mihomo_binary_path.as_deref())
    }

    fn build_runtime_injection_config(&self) -> RuntimeInjectionConfig {
        RuntimeInjectionConfig {
            mixed_port: self.syncable.mixed_port,
            allow_lan: self.syncable.allow_lan,
            ipv6: self.syncable.ipv6,
            mode: parse_proxy_mode(&self.syncable.proxy_mode),
            log_level: parse_log_level(&self.syncable.log_level),
            control_endpoint: self.config.control_endpoint.clone(),
            tun_enabled: self.syncable.tun_enabled,
            tun: TunInjectionConfig {
                stack: self.syncable.tun.stack.clone(),
                auto_route: self.syncable.tun.auto_route,
                strict_route: self.syncable.tun.strict_route,
                dns_hijack: self.syncable.tun.dns_hijack.clone(),
                mtu: self.syncable.tun.mtu,
                route_exclude_address: self.syncable.tun.route_exclude_address.clone(),
                interface_name: self.local.tun_interface_name.clone(),
            },
            unified_delay: self.syncable.unified_delay,
            dns: self.syncable.dns.clone(),
            external_controller: self.syncable.external_controller.clone(),
        }
    }

    async fn stop_supervisor_checked(&mut self) -> Result<(), CoreError> {
        match &self.supervisor {
            KernelSupervisor::Direct(_) => Ok(self.supervisor.stop().await?),
            KernelSupervisor::Service(_) if self.supervisor.is_running() => {
                Ok(self.supervisor.stop().await?)
            }
            KernelSupervisor::Service(_) => Ok(()),
        }
    }

    async fn stop_supervisor_best_effort(&mut self) -> Result<(), CoreError> {
        match &self.supervisor {
            KernelSupervisor::Direct(_) => Ok(self.supervisor.stop().await?),
            KernelSupervisor::Service(_) if self.supervisor.is_running() => {
                Ok(self.supervisor.stop().await?)
            }
            KernelSupervisor::Service(_) => Ok(()),
        }
    }

    fn remove_stale_unix_socket(&self) {
        #[cfg(unix)]
        if let ControlEndpoint::UnixSocket(ref path) = self.config.control_endpoint {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn build_webdav_backend(cfg: &WebDavConfig) -> Result<WebDavBackend, CoreError> {
    if cfg.url.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "WebDAV server URL must be configured first".into(),
        ));
    }
    let endpoint = WebDavEndpoint::new(
        cfg.url.clone(),
        cfg.username.clone(),
        cfg.password.clone(),
        cfg.remote_dir.clone(),
    );
    Ok(WebDavBackend::new(endpoint)?)
}

fn resolve_backup_passphrase(
    override_pass: Option<&str>,
    configured_pass: &str,
) -> Result<String, CoreError> {
    let chosen = override_pass
        .filter(|s| !s.is_empty())
        .unwrap_or(configured_pass);
    if chosen.is_empty() {
        return Err(CoreError::InvalidInput(
            "backup encryption passphrase must not be empty".into(),
        ));
    }
    Ok(chosen.to_owned())
}

fn read_optional_override(
    manager: &ConfigManager,
    file_name: &str,
) -> Result<Option<String>, CoreError> {
    match manager.read_override_file(file_name) {
        Ok(content) => Ok(Some(content)),
        Err(verve_config::ConfigError::Io(err)) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CoreError::Config(err)),
    }
}

fn ensure_file_exists(path: &std::path::Path) -> Result<(), CoreError> {
    if !path.exists() {
        verve_config::atomic_write_str(path, "")?;
    }
    Ok(())
}

fn config_diagnostics_to_compile_diags(diags: Vec<ConfigDiagnostic>) -> Vec<CompileDiagnostic> {
    if diags.is_empty() {
        return vec![CompileDiagnostic {
            stage: "preflight".into(),
            line: None,
            column: None,
            message: "kernel preflight validation failed".into(),
        }];
    }
    diags
        .into_iter()
        .map(|diag| CompileDiagnostic {
            stage: "preflight".into(),
            line: diag.line,
            column: diag.column,
            message: diag.message,
        })
        .collect()
}

fn overlay_cached_delays(topology: &mut ProxyTopology, delay_cache: &BTreeMap<String, u16>) {
    for (name, node) in &mut topology.nodes {
        if node.latest_delay_ms.is_none()
            && let Some(&cached) = delay_cache.get(name)
        {
            node.latest_delay_ms = Some(cached);
        }
    }
}

fn is_builtin_proxy_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_uppercase().as_str(),
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE"
    )
}

async fn probe_service_status(client: Option<Arc<dyn ServiceIpcClient>>) -> ServiceStatus {
    match client {
        Some(client) => match client.query_remote_status().await {
            Ok(remote) => ServiceStatus::Available {
                running_pid: if remote.running { remote.pid } else { None },
            },
            Err(err) => ServiceStatus::Unavailable {
                reason: Some(err.to_string()),
            },
        },
        None => ServiceStatus::Unavailable {
            reason: Some("service IPC client is not configured".into()),
        },
    }
}

fn parse_proxy_mode(raw: &str) -> ProxyMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "global" => ProxyMode::Global,
        "direct" => ProxyMode::Direct,
        _ => ProxyMode::Rule,
    }
}

fn proxy_mode_to_str(mode: ProxyMode) -> &'static str {
    match mode {
        ProxyMode::Rule => "rule",
        ProxyMode::Global => "global",
        ProxyMode::Direct => "direct",
    }
}

fn parse_log_level(raw: &str) -> LogLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "debug" => LogLevel::Debug,
        "warning" | "warn" => LogLevel::Warning,
        "error" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

fn send_reply<T>(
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

async fn recv_optional_os_event(
    rx: &mut Option<broadcast::Receiver<OsEvent>>,
) -> Result<OsEvent, broadcast::error::RecvError> {
    match rx {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

fn parse_hotkeys_map(cfg: &HotkeysConfig) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, CoreError> {
    let mut map = BTreeMap::new();
    for (action, raw) in [
        (HotkeyAction::ToggleWindow, cfg.toggle_window.as_deref()),
        (
            HotkeyAction::ToggleSystemProxy,
            cfg.toggle_system_proxy.as_deref(),
        ),
        (HotkeyAction::ToggleTun, cfg.toggle_tun.as_deref()),
        (
            HotkeyAction::CycleProxyMode,
            cfg.cycle_proxy_mode.as_deref(),
        ),
        (HotkeyAction::RestartKernel, cfg.restart_kernel.as_deref()),
    ] {
        if let Some(shortcut) = raw {
            let spec = HotkeySpec::parse(shortcut).map_err(|err| {
                CoreError::InvalidInput(format!("invalid hotkey for `{action}`: {err}"))
            })?;
            map.insert(action, spec);
        }
    }
    Ok(map)
}
