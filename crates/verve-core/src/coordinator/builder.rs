//! Coordinator configuration, handle, and [`MihomoCoordinatorBuilder`] factories.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use verve_compiler::{CompilerPipeline, QuickJsScriptEngine, ScriptEngine};
use verve_config::ConfigManager;
use verve_kernel::{
    ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor, KernelSupervisor, ProxyKernel,
    ServiceIpcClient,
};
use verve_kernel_mihomo::{
    DEFAULT_PREFLIGHT_TIMEOUT, DEFAULT_RELOAD_TIMEOUT, MihomoKernel, MihomoKernelConfig,
    discover_mihomo_binary,
};
use verve_sync::DynBackupBackend;
use verve_sys::{
    AutoLaunchBackend, InMemoryAutoLaunchBackend, InMemorySystemProxyBackend, OsAutoLaunchBackend,
    OsEventBus, OsSystemProxyBackend, SysError, SystemProxyBackend, SystemProxySnapshot,
    SystemProxyState, WindowsServiceScmState,
};

use crate::commands::CommandBus;
use crate::coordinator::AppCoordinator;
use crate::dynamic_kernel::DynamicMihomoKernel;
use crate::error::CoreError;
use crate::exit_ip::ExitIpLookup;
use crate::service_ipc::ServiceControlBackend;
use crate::snapshot::{AppSnapshot, SnapshotStore};
use crate::subscription::SubscriptionFetcher;
use crate::telemetry::{
    DEFAULT_CLOSED_CONNECTIONS_CAPACITY, DEFAULT_LOG_CAPACITY, DEFAULT_TRAFFIC_HISTORY_CAPACITY,
    TelemetryHub,
};
use crate::updater::{UpdateChecker, UpdateDownloader, UpdateInstaller};
use verve_config::{LocalMachineConfig, StoreNotice, SyncableConfig};

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_COMMAND_BUFFER_CAPACITY: usize = 64;
const DEFAULT_KERNEL_WATCHDOG_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_CRASH_RESTART_BASE_DELAY: Duration = Duration::from_secs(1);

/// Callback invoked when `local.mihomo_binary_path` or discovered kernel binary path updates.
pub type BinaryPathUpdater = Arc<dyn Fn(PathBuf) + Send + Sync>;

/// Optional read-only probe returning `(WindowsServiceScmState, system_uptime)` for cold-boot
/// `verve-service` pipe readiness retries (defaults to unprivileged Windows SCM + `GetTickCount64`
/// on Windows, or overridable for deterministic cross-platform headless tests).
pub type BootServiceScmProbe =
    Arc<dyn Fn() -> Option<(WindowsServiceScmState, Duration)> + Send + Sync>;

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
    /// Whether the coordinator should automatically probe `verve-service`, start the kernel for
    /// any active profile, and apply desired OS system proxy intent immediately on startup.
    ///
    /// Defaults to `false` so headless unit/integration tests remain deterministic; desktop
    /// bootstrap should enable this via [`Self::with_auto_start_on_boot`].
    pub auto_start_on_boot: bool,
    /// Whether the coordinator should trigger an automatic startup release check when
    /// `local.auto_check_updates` is `true`.
    ///
    /// Defaults to `false` so headless tests never hit the network unexpectedly; desktop
    /// bootstrap enables this via [`MihomoCoordinatorBuilder::auto_check_updates_on_boot`].
    pub auto_check_updates_on_boot: bool,
    /// Whether this process was launched by OS login auto-start (`--autostart`).
    ///
    /// When `true`, background startup release checks stagger an extra 15 s after
    /// `initial_bootstrap_settled` to avoid login I/O storms, and transient offline boot failures
    /// arm a one-shot retry on the first `OsEvent::NetworkChanged`.
    pub launched_at_login: bool,
    /// Whether this process is running in portable mode (`.portable` marker next to executable).
    ///
    /// Defaults to `false` in [`CoordinatorConfig::default`] for deterministic headless tests and
    /// to [`verve_config::is_portable_install()`] in [`MihomoCoordinatorBuilder`].
    pub portable_mode: bool,
    /// Whether to precheck TCP bindability of `mixed_port` before starting the kernel or
    /// changing `mixed_port`.
    ///
    /// Defaults to `false` in [`CoordinatorConfig::default`] so mock-kernel unit tests do not
    /// collide with a developer's locally running proxy on port `7897`, and defaults to `true`
    /// in [`MihomoCoordinatorBuilder`].
    pub precheck_mixed_port: bool,
    /// Polling cadence for live kernel crash detection and System Proxy Guard checks.
    pub kernel_watchdog_interval: Duration,
    /// Optional override for System Proxy Guard check interval (primarily for fast tests).
    pub sysproxy_guard_interval_override: Option<Duration>,
    /// Optional override for the TUN device startup/toggle verification grace window
    /// (primarily for fast deterministic tests).
    pub tun_start_verify_timeout_override: Option<Duration>,
    /// Optional override probe for Windows SCM state + OS uptime during cold-boot service retries.
    pub boot_service_scm_probe: Option<BootServiceScmProbe>,
    /// Optional override backoff delays for cold-boot `verve-service` pipe readiness retries.
    pub boot_service_retry_delays_override: Option<Vec<Duration>>,
    /// Optional override total time budget for cold-boot `verve-service` retries (defaults to 25 s).
    pub boot_service_retry_max_window_override: Option<Duration>,
    /// Optional override safety timeout before `initial_bootstrap_settled` force-settles (defaults to 30 s).
    pub bootstrap_settle_timeout_override: Option<Duration>,
    /// Optional override stagger delay before running the startup automatic update check when
    /// [`Self::launched_at_login`] is `true` (defaults to 15 s).
    pub autostart_update_check_delay_override: Option<Duration>,
    /// Optional override stagger delay before running the initial due remote profile auto-update
    /// check after `initial_bootstrap_settled` resolves (defaults to 3 s).
    pub initial_profile_update_delay_override: Option<Duration>,
    /// First automatic restart delay after an unexpected kernel exit; later attempts double it
    /// (1 s, 2 s, 4 s by default) until more than three crashes within 60 s stop the retries.
    pub crash_restart_base_delay: Duration,
    /// Release base URLs tried in order when downloading geo databases missing before the first
    /// kernel start. Empty (the [`CoordinatorConfig::default`]) disables the download so headless
    /// tests never touch the network; [`MihomoCoordinatorBuilder`] uses
    /// [`crate::DEFAULT_GEO_DATA_SOURCES`].
    pub geo_data_sources: Vec<String>,
    /// Gates scheduled background GeoData auto-update checks (`syncable.geo_auto_update_interval_days`).
    ///
    /// Defaults to `false` in [`CoordinatorConfig::default`] so headless tests never make
    /// unintended external network requests; [`MihomoCoordinatorBuilder`] sets this to `true`.
    pub allow_online_geo_download: bool,
    /// Optional override stagger delay before running the initial due GeoData check after
    /// `initial_bootstrap_settled` (defaults to 3 s; useful for fast deterministic tests).
    pub initial_geo_update_delay_override: Option<Duration>,
    /// Optional override wall clock (Unix seconds) for GeoData schedule checks (defaults to UTC
    /// system time; useful for deterministic virtual-clock tests).
    pub geo_clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    /// Optional directory containing bundled default geo databases (such as `<exe_dir>/geodata`)
    /// seeded into the runtime directory when missing so offline first starts work without network
    /// access. `None` (the [`CoordinatorConfig::default`]) disables bundled seeding;
    /// [`MihomoCoordinatorBuilder`] defaults to [`crate::default_bundled_geo_data_dir`].
    pub bundled_geo_data_dir: Option<PathBuf>,
    /// Optional callback notified whenever the resolved Mihomo executable path changes.
    pub binary_path_updater: Option<BinaryPathUpdater>,
    /// Optional override backend for OS system proxy takeover (defaults to [`OsSystemProxyBackend`]
    /// or [`InMemorySystemProxyBackend`] when `VERVE_DRY_RUN_SYSPROXY=1`).
    pub system_proxy_backend: Option<Arc<dyn SystemProxyBackend>>,
    /// Optional privileged `verve-service` IPC client used when `local.service_mode_enabled` is `true`.
    pub service_ipc_client: Option<Arc<dyn ServiceIpcClient>>,
    /// Optional override remote subscription HTTP fetcher (defaults to [`crate::ReqwestSubscriptionFetcher`]).
    pub subscription_fetcher: Option<Arc<dyn SubscriptionFetcher>>,
    /// Optional override OS login auto-launch backend (defaults to [`OsAutoLaunchBackend`]
    /// or [`InMemoryAutoLaunchBackend`] when `VERVE_DRY_RUN_SYSPROXY=1`).
    pub auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    /// Optional override service install/uninstall backend (defaults to [`crate::OsServiceControlBackend`]).
    pub service_control_backend: Option<Arc<dyn ServiceControlBackend>>,
    /// Optional override backup/sync backend for WebDAV commands (useful for deterministic tests).
    pub backup_backend: Option<Arc<dyn DynBackupBackend>>,
    /// Optional override wall clock (Unix seconds) used for WebDAV auto-sync scheduling and
    /// snapshot timestamps (defaults to system UTC clock; useful for virtual-clock tests).
    pub webdav_clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
    /// Optional override periodic scheduler tick interval (defaults to 60 s; useful for fast tests).
    pub auto_update_tick_interval_override: Option<Duration>,
    /// Optional override base exponential backoff delay in seconds after a failed WebDAV auto-sync
    /// (defaults to 300 s / 5 minutes).
    pub webdav_failure_backoff_base_override: Option<i64>,
    /// Optional override Argon2id KDF parameters for WebDAV archives (defaults to OWASP params;
    /// useful for fast deterministic tests).
    pub webdav_kdf_params_override: Option<verve_sync::ArchiveKdfParams>,
    /// Optional override release update checker (defaults to [`crate::GitHubUpdateChecker`]).
    pub update_checker: Option<Arc<dyn UpdateChecker>>,
    /// Optional override installer binary downloader (defaults to [`crate::ReqwestUpdateDownloader`]).
    pub update_downloader: Option<Arc<dyn UpdateDownloader>>,
    /// Optional override native installer launcher (defaults to [`crate::WindowsNsisInstaller`]).
    pub update_installer: Option<Arc<dyn UpdateInstaller>>,
    /// Optional override on-demand exit IP lookup client (defaults to [`crate::ReqwestExitIpLookup`]).
    pub exit_ip_lookup: Option<Arc<dyn ExitIpLookup>>,
    /// Optional shared OS event bus for global hotkey registration and event dispatch.
    pub os_events: Option<OsEventBus>,
    /// Optional replacement for the device-local network identity reader.
    pub network_identity_backend: Option<Arc<dyn verve_sys::NetworkIdentityBackend>>,
}

impl CoordinatorConfig {
    /// Enables or disables automatic boot-time service probe, kernel start, and sysproxy apply.
    pub fn with_auto_start_on_boot(mut self, enabled: bool) -> Self {
        self.auto_start_on_boot = enabled;
        self
    }

    /// Enables or disables automatic boot-time release update checking (respecting `local.auto_check_updates`).
    pub fn with_auto_check_updates_on_boot(mut self, enabled: bool) -> Self {
        self.auto_check_updates_on_boot = enabled;
        self
    }

    /// Marks whether this process was launched by OS login auto-start (`--autostart`).
    pub fn with_launched_at_login(mut self, enabled: bool) -> Self {
        self.launched_at_login = enabled;
        self
    }

    /// Marks whether this process is running in portable mode (`.portable` next to exe).
    pub fn with_portable_mode(mut self, enabled: bool) -> Self {
        self.portable_mode = enabled;
        self
    }

    /// Enables or disables `mixed_port` TCP bindability prechecks before kernel start/port change.
    pub fn with_port_precheck(mut self, enabled: bool) -> Self {
        self.precheck_mixed_port = enabled;
        self
    }

    /// Sets the directory containing bundled default geo databases for offline first-start seeding.
    pub fn with_bundled_geo_data_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.bundled_geo_data_dir = dir;
        self
    }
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
            .field("auto_start_on_boot", &self.auto_start_on_boot)
            .field(
                "auto_check_updates_on_boot",
                &self.auto_check_updates_on_boot,
            )
            .field("launched_at_login", &self.launched_at_login)
            .field("portable_mode", &self.portable_mode)
            .field("precheck_mixed_port", &self.precheck_mixed_port)
            .field("kernel_watchdog_interval", &self.kernel_watchdog_interval)
            .field(
                "sysproxy_guard_interval_override",
                &self.sysproxy_guard_interval_override,
            )
            .field(
                "tun_start_verify_timeout_override",
                &self.tun_start_verify_timeout_override,
            )
            .field(
                "has_boot_service_scm_probe",
                &self.boot_service_scm_probe.is_some(),
            )
            .field(
                "boot_service_retry_delays_override",
                &self.boot_service_retry_delays_override,
            )
            .field(
                "boot_service_retry_max_window_override",
                &self.boot_service_retry_max_window_override,
            )
            .field(
                "bootstrap_settle_timeout_override",
                &self.bootstrap_settle_timeout_override,
            )
            .field(
                "autostart_update_check_delay_override",
                &self.autostart_update_check_delay_override,
            )
            .field(
                "initial_profile_update_delay_override",
                &self.initial_profile_update_delay_override,
            )
            .field("crash_restart_base_delay", &self.crash_restart_base_delay)
            .field("geo_data_sources", &self.geo_data_sources)
            .field("allow_online_geo_download", &self.allow_online_geo_download)
            .field(
                "initial_geo_update_delay_override",
                &self.initial_geo_update_delay_override,
            )
            .field("has_custom_geo_clock", &self.geo_clock.is_some())
            .field(
                "auto_update_tick_interval_override",
                &self.auto_update_tick_interval_override,
            )
            .field("bundled_geo_data_dir", &self.bundled_geo_data_dir)
            .field(
                "has_binary_path_updater",
                &self.binary_path_updater.is_some(),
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
            .field("has_custom_webdav_clock", &self.webdav_clock.is_some())
            .field(
                "auto_update_tick_interval_override",
                &self.auto_update_tick_interval_override,
            )
            .field(
                "webdav_failure_backoff_base_override",
                &self.webdav_failure_backoff_base_override,
            )
            .field(
                "webdav_kdf_params_override",
                &self.webdav_kdf_params_override,
            )
            .field("has_custom_update_checker", &self.update_checker.is_some())
            .field(
                "has_custom_update_downloader",
                &self.update_downloader.is_some(),
            )
            .field(
                "has_custom_update_installer",
                &self.update_installer.is_some(),
            )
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
            auto_start_on_boot: false,
            auto_check_updates_on_boot: false,
            launched_at_login: false,
            portable_mode: false,
            precheck_mixed_port: false,
            kernel_watchdog_interval: DEFAULT_KERNEL_WATCHDOG_INTERVAL,
            sysproxy_guard_interval_override: None,
            tun_start_verify_timeout_override: None,
            boot_service_scm_probe: None,
            boot_service_retry_delays_override: None,
            boot_service_retry_max_window_override: None,
            bootstrap_settle_timeout_override: None,
            autostart_update_check_delay_override: None,
            initial_profile_update_delay_override: None,
            crash_restart_base_delay: DEFAULT_CRASH_RESTART_BASE_DELAY,
            geo_data_sources: Vec::new(),
            allow_online_geo_download: false,
            initial_geo_update_delay_override: None,
            geo_clock: None,
            bundled_geo_data_dir: None,
            binary_path_updater: None,
            system_proxy_backend: None,
            service_ipc_client: None,
            subscription_fetcher: None,
            auto_launch_backend: None,
            service_control_backend: None,
            backup_backend: None,
            webdav_clock: None,
            auto_update_tick_interval_override: None,
            webdav_failure_backoff_base_override: None,
            webdav_kdf_params_override: None,
            update_checker: None,
            update_downloader: None,
            update_installer: None,
            exit_ip_lookup: None,
            os_events: None,
            network_identity_backend: None,
        }
    }
}

/// Default upper bound awaited by [`CoordinatorHandle::shutdown`] before aborting a wedged
/// coordinator loop task so application exit never hangs indefinitely.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Handle to a running [`AppCoordinator`] task exposing its command bus, snapshots, and telemetry hub.
pub struct CoordinatorHandle<K: ProxyKernel> {
    bus: CommandBus,
    snapshots: Arc<SnapshotStore>,
    telemetry: TelemetryHub<K>,
    kernel: Arc<K>,
    initial_bootstrap_settled: tokio::sync::watch::Receiver<bool>,
    task: Option<JoinHandle<()>>,
}

impl<K: ProxyKernel> CoordinatorHandle<K> {
    pub(super) fn new(
        bus: CommandBus,
        snapshots: Arc<SnapshotStore>,
        telemetry: TelemetryHub<K>,
        kernel: Arc<K>,
        initial_bootstrap_settled: tokio::sync::watch::Receiver<bool>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            bus,
            snapshots,
            telemetry,
            kernel,
            initial_bootstrap_settled,
            task: Some(task),
        }
    }

    /// Returns a cloned watch receiver signalling when initial boot reconciliation (geo download,
    /// kernel start, and any cold-boot `verve-service` retries) has settled or hit its 30 s cap.
    pub fn subscribe_initial_bootstrap_settled(&self) -> tokio::sync::watch::Receiver<bool> {
        self.initial_bootstrap_settled.clone()
    }

    /// Returns `true` once the coordinator's initial bootstrap phase has settled.
    pub fn is_initial_bootstrap_settled(&self) -> bool {
        *self.initial_bootstrap_settled.borrow()
    }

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

    /// Shuts down the coordinator cleanly and awaits background task exit within
    /// [`DEFAULT_SHUTDOWN_TIMEOUT`].
    pub async fn shutdown(&mut self) -> Result<(), CoreError> {
        self.shutdown_with_timeout(DEFAULT_SHUTDOWN_TIMEOUT).await
    }

    /// Shuts down the coordinator cleanly and awaits background task exit up to `timeout`.
    ///
    /// If the coordinator loop does not terminate before `timeout` expires (for example because an
    /// OS call or IPC pipe is wedged), the background task handle is aborted so application exit
    /// never hangs indefinitely.
    pub async fn shutdown_with_timeout(&mut self, timeout: Duration) -> Result<(), CoreError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let send_res = match tokio::time::timeout_at(deadline, self.bus.shutdown()).await {
            Ok(res) => res,
            Err(_) => {
                tracing::warn!(
                    timeout_ms = timeout.as_millis(),
                    "coordinator shutdown command timed out; aborting background task"
                );
                if let Some(task) = self.task.take() {
                    task.abort();
                }
                return Ok(());
            }
        };
        if let Some(mut task) = self.task.take() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                tracing::warn!(
                    timeout_ms = timeout.as_millis(),
                    "coordinator shutdown deadline reached before loop exited; aborting task"
                );
                task.abort();
            } else if tokio::time::timeout(remaining, &mut task).await.is_err() {
                tracing::warn!(
                    timeout_ms = timeout.as_millis(),
                    "coordinator loop did not exit within shutdown timeout; aborting task"
                );
                task.abort();
            }
        }
        send_res
    }
}

/// Resolves a default [`DynamicMihomoKernel`] from an optional explicit binary path, local config,
/// or OS discovery, falling back to an idle placeholder (`"mihomo"`) when no binary exists yet.
pub fn resolve_default_mihomo_kernel(
    explicit_binary: Option<&Path>,
    work_dir: PathBuf,
    endpoint: ControlEndpoint,
    secret: Option<String>,
    request_timeout: Duration,
    preflight_timeout: Duration,
) -> (DynamicMihomoKernel, Option<PathBuf>) {
    let discovered = explicit_binary
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
        .or_else(|| discover_mihomo_binary(explicit_binary));
    let binary_path = discovered
        .clone()
        .unwrap_or_else(|| PathBuf::from("mihomo"));
    let kernel = DynamicMihomoKernel::new(MihomoKernelConfig {
        binary_path,
        work_dir,
        endpoint,
        secret,
        request_timeout,
        reload_timeout: DEFAULT_RELOAD_TIMEOUT,
        preflight_timeout,
    });
    (kernel, discovered)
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
    auto_start_on_boot: bool,
    auto_check_updates_on_boot: bool,
    launched_at_login: bool,
    precheck_mixed_port: bool,
    kernel_watchdog_interval: Duration,
    geo_data_sources: Vec<String>,
    bundled_geo_data_dir: Option<PathBuf>,
    system_proxy_backend: Option<Arc<dyn SystemProxyBackend>>,
    service_ipc_client: Option<Arc<dyn ServiceIpcClient>>,
    subscription_fetcher: Option<Arc<dyn SubscriptionFetcher>>,
    auto_launch_backend: Option<Arc<dyn AutoLaunchBackend>>,
    service_control_backend: Option<Arc<dyn ServiceControlBackend>>,
    backup_backend: Option<Arc<dyn DynBackupBackend>>,
    update_checker: Option<Arc<dyn UpdateChecker>>,
    update_downloader: Option<Arc<dyn UpdateDownloader>>,
    update_installer: Option<Arc<dyn UpdateInstaller>>,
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
            auto_start_on_boot: false,
            auto_check_updates_on_boot: false,
            launched_at_login: false,
            precheck_mixed_port: true,
            kernel_watchdog_interval: DEFAULT_KERNEL_WATCHDOG_INTERVAL,
            geo_data_sources: crate::geo::DEFAULT_GEO_DATA_SOURCES
                .iter()
                .map(|source| (*source).to_owned())
                .collect(),
            bundled_geo_data_dir: crate::geo::default_bundled_geo_data_dir(),
            system_proxy_backend: None,
            service_ipc_client: None,
            subscription_fetcher: None,
            auto_launch_backend: None,
            service_control_backend: None,
            backup_backend: None,
            update_checker: None,
            update_downloader: None,
            update_installer: None,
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

    /// Enables or disables automatic boot-time service probe, kernel start, and sysproxy re-apply.
    pub fn auto_start_on_boot(mut self, enabled: bool) -> Self {
        self.auto_start_on_boot = enabled;
        self
    }

    /// Enables or disables automatic boot-time release update checks (when `local.auto_check_updates` is `true`).
    pub fn auto_check_updates_on_boot(mut self, enabled: bool) -> Self {
        self.auto_check_updates_on_boot = enabled;
        self
    }

    /// Marks whether this process was started by OS login auto-launch (`--autostart`).
    pub fn launched_at_login(mut self, enabled: bool) -> Self {
        self.launched_at_login = enabled;
        self
    }

    /// Enables or disables TCP bindability prechecks on `mixed_port` (defaults to `true`).
    pub fn precheck_mixed_port(mut self, enabled: bool) -> Self {
        self.precheck_mixed_port = enabled;
        self
    }

    /// Sets the live kernel crash watchdog polling interval.
    pub fn kernel_watchdog_interval(mut self, interval: Duration) -> Self {
        self.kernel_watchdog_interval = interval;
        self
    }

    /// Overrides the geo database release mirrors used before the first kernel start (an empty
    /// list disables the download and lets Mihomo fetch missing databases itself).
    pub fn geo_data_sources(mut self, sources: Vec<String>) -> Self {
        self.geo_data_sources = sources;
        self
    }

    /// Overrides the directory containing bundled default geo databases seeded into the runtime
    /// directory when missing (`None` disables bundled seeding).
    pub fn bundled_geo_data_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.bundled_geo_data_dir = dir;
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

    /// Overrides the installer downloader used by `DownloadUpdate`.
    pub fn update_downloader(mut self, downloader: Arc<dyn UpdateDownloader>) -> Self {
        self.update_downloader = Some(downloader);
        self
    }

    /// Overrides the native installer launcher used by `InstallUpdate`.
    pub fn update_installer(mut self, installer: Arc<dyn UpdateInstaller>) -> Self {
        self.update_installer = Some(installer);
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
    ///
    /// Returns [`CoreError::KernelBinaryNotFound`] if no Mihomo binary can be located.
    /// For desktop startup that must stay alive in idle mode until a binary is configured, use
    /// [`Self::spawn_or_idle`].
    pub fn spawn(self) -> Result<CoordinatorHandle<MihomoKernel>, CoreError> {
        let config_manager = ConfigManager::open(&self.root_dir)?;
        let loaded = load_settings_for_startup(&config_manager)?;
        let (syncable, local) = (&loaded.syncable, &loaded.local);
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
            reload_timeout: DEFAULT_RELOAD_TIMEOUT,
            preflight_timeout: self.preflight_timeout,
        }));

        let compiler = CompilerPipeline::new(self.script_engine);
        let supervisor = build_initial_supervisor(
            local.service_mode_enabled,
            self.service_ipc_client.as_ref(),
            &control_endpoint,
        );
        let coord_config = CoordinatorConfig {
            control_endpoint,
            kernel_binary_path: Some(binary_path),
            startup_timeout: self.startup_timeout,
            command_buffer_capacity: self.command_buffer_capacity,
            traffic_history_capacity: self.traffic_history_capacity,
            log_capacity: self.log_capacity,
            closed_connections_capacity: self.closed_connections_capacity,
            auto_start_on_boot: self.auto_start_on_boot,
            auto_check_updates_on_boot: self.auto_check_updates_on_boot,
            launched_at_login: self.launched_at_login,
            portable_mode: verve_config::is_portable_install(),
            precheck_mixed_port: self.precheck_mixed_port,
            kernel_watchdog_interval: self.kernel_watchdog_interval,
            sysproxy_guard_interval_override: None,
            tun_start_verify_timeout_override: None,
            boot_service_scm_probe: None,
            boot_service_retry_delays_override: None,
            boot_service_retry_max_window_override: None,
            bootstrap_settle_timeout_override: None,
            autostart_update_check_delay_override: None,
            initial_profile_update_delay_override: None,
            crash_restart_base_delay: DEFAULT_CRASH_RESTART_BASE_DELAY,
            geo_data_sources: self.geo_data_sources,
            allow_online_geo_download: true,
            initial_geo_update_delay_override: None,
            geo_clock: None,
            bundled_geo_data_dir: self.bundled_geo_data_dir,
            binary_path_updater: None,
            system_proxy_backend: self.system_proxy_backend,
            service_ipc_client: self.service_ipc_client,
            subscription_fetcher: self.subscription_fetcher,
            auto_launch_backend: self.auto_launch_backend,
            service_control_backend: self.service_control_backend,
            backup_backend: self.backup_backend,
            webdav_clock: None,
            auto_update_tick_interval_override: None,
            webdav_failure_backoff_base_override: None,
            webdav_kdf_params_override: None,
            update_checker: self.update_checker,
            update_downloader: self.update_downloader,
            update_installer: self.update_installer,
            exit_ip_lookup: self.exit_ip_lookup,
            os_events: self.os_events,
            network_identity_backend: None,
        };

        AppCoordinator::spawn_with_loaded(
            config_manager,
            loaded,
            compiler,
            supervisor,
            kernel,
            coord_config,
        )
    }

    /// Opens configuration storage and spawns [`AppCoordinator`] with a [`DynamicMihomoKernel`],
    /// gracefully falling back to idle mode when no Mihomo binary is installed yet and wiring
    /// live binary-path updates whenever `local.mihomo_binary_path` changes.
    pub fn spawn_or_idle(self) -> Result<CoordinatorHandle<DynamicMihomoKernel>, CoreError> {
        let config_manager = ConfigManager::open(&self.root_dir)?;
        let loaded = load_settings_for_startup(&config_manager)?;
        let (syncable, local) = (&loaded.syncable, &loaded.local);

        let control_endpoint = self
            .control_endpoint
            .unwrap_or_else(|| ControlEndpoint::default_for_session("default"));

        let initial_secret = self.secret.or_else(|| {
            (syncable.external_controller.enabled
                && !syncable.external_controller.secret.is_empty())
            .then(|| syncable.external_controller.secret.clone())
        });

        let preferred_bin = self
            .binary_path
            .as_deref()
            .or(local.mihomo_binary_path.as_deref());
        let (dynamic_kernel, discovered) = resolve_default_mihomo_kernel(
            preferred_bin,
            config_manager.runtime_dir(),
            control_endpoint.clone(),
            initial_secret,
            self.request_timeout,
            self.preflight_timeout,
        );
        if discovered.is_none() {
            tracing::warn!(
                "mihomo binary not found; starting coordinator in idle mode until kernel binary is configured"
            );
        }

        let kernel = Arc::new(dynamic_kernel);
        let kernel_for_updater = Arc::clone(&kernel);
        let binary_path_updater: BinaryPathUpdater = Arc::new(move |new_path: PathBuf| {
            kernel_for_updater.set_binary_path(new_path);
        });

        let compiler = CompilerPipeline::new(self.script_engine);
        let supervisor = build_initial_supervisor(
            local.service_mode_enabled,
            self.service_ipc_client.as_ref(),
            &control_endpoint,
        );
        let coord_config = CoordinatorConfig {
            control_endpoint,
            kernel_binary_path: self.binary_path,
            startup_timeout: self.startup_timeout,
            command_buffer_capacity: self.command_buffer_capacity,
            traffic_history_capacity: self.traffic_history_capacity,
            log_capacity: self.log_capacity,
            closed_connections_capacity: self.closed_connections_capacity,
            auto_start_on_boot: self.auto_start_on_boot,
            auto_check_updates_on_boot: self.auto_check_updates_on_boot,
            launched_at_login: self.launched_at_login,
            portable_mode: verve_config::is_portable_install(),
            precheck_mixed_port: self.precheck_mixed_port,
            kernel_watchdog_interval: self.kernel_watchdog_interval,
            sysproxy_guard_interval_override: None,
            tun_start_verify_timeout_override: None,
            boot_service_scm_probe: None,
            boot_service_retry_delays_override: None,
            boot_service_retry_max_window_override: None,
            bootstrap_settle_timeout_override: None,
            autostart_update_check_delay_override: None,
            initial_profile_update_delay_override: None,
            crash_restart_base_delay: DEFAULT_CRASH_RESTART_BASE_DELAY,
            geo_data_sources: self.geo_data_sources,
            allow_online_geo_download: true,
            initial_geo_update_delay_override: None,
            geo_clock: None,
            bundled_geo_data_dir: self.bundled_geo_data_dir,
            binary_path_updater: Some(binary_path_updater),
            system_proxy_backend: self.system_proxy_backend,
            service_ipc_client: self.service_ipc_client,
            subscription_fetcher: self.subscription_fetcher,
            auto_launch_backend: self.auto_launch_backend,
            service_control_backend: self.service_control_backend,
            backup_backend: self.backup_backend,
            webdav_clock: None,
            auto_update_tick_interval_override: None,
            webdav_failure_backoff_base_override: None,
            webdav_kdf_params_override: None,
            update_checker: self.update_checker,
            update_downloader: self.update_downloader,
            update_installer: self.update_installer,
            exit_ip_lookup: self.exit_ip_lookup,
            os_events: self.os_events,
            network_identity_backend: None,
        };

        AppCoordinator::spawn_with_loaded(
            config_manager,
            loaded,
            compiler,
            supervisor,
            kernel,
            coord_config,
        )
    }
}

fn build_initial_supervisor(
    service_mode_enabled: bool,
    service_ipc_client: Option<&Arc<dyn ServiceIpcClient>>,
    control_endpoint: &ControlEndpoint,
) -> KernelSupervisor {
    if service_mode_enabled && let Some(client) = service_ipc_client {
        KernelSupervisor::Service(DaemonIpcSupervisor::new(
            Arc::clone(client),
            "mihomo",
            control_endpoint.as_str_lossy().into_owned(),
        ))
    } else {
        KernelSupervisor::Direct(DirectProcessSupervisor::new())
    }
}

#[derive(Clone)]
pub(crate) struct SharedSystemProxyBackend(pub(crate) Arc<dyn SystemProxyBackend>);

impl SystemProxyBackend for SharedSystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        self.0.get_current()
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        self.0.apply(snapshot)
    }

    fn get_detailed(&self) -> Result<SystemProxyState, SysError> {
        self.0.get_detailed()
    }

    fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
        self.0.apply_detailed(state)
    }
}

pub(super) fn is_dry_run_env() -> bool {
    std::env::var_os("VERVE_DRY_RUN_SYSPROXY")
        .is_some_and(|val| val == "1" || val.eq_ignore_ascii_case("true"))
}

pub(super) fn default_system_proxy_backend() -> Arc<dyn SystemProxyBackend> {
    if is_dry_run_env() {
        Arc::new(InMemorySystemProxyBackend::default())
    } else {
        Arc::new(OsSystemProxyBackend)
    }
}

pub(crate) const fn auto_launch_args(silent_start: bool) -> &'static [&'static str] {
    if silent_start {
        &["--autostart", "--silent"]
    } else {
        &["--autostart"]
    }
}

pub(super) fn default_auto_launch_backend(
    silent_start: bool,
) -> Result<Arc<dyn AutoLaunchBackend>, CoreError> {
    if is_dry_run_env() {
        return Ok(Arc::new(InMemoryAutoLaunchBackend::default()));
    }
    let exe = std::env::current_exe().map_err(|err| CoreError::Sys(SysError::Io(err)))?;
    let args = auto_launch_args(silent_start);
    // Keep debug (`cargo run`) builds separate from installed release builds so development
    // sessions never overwrite `HKCU\Run\Verve`.
    let app_name = if verve_config::is_dev_build() {
        verve_config::DEV_APP_NAME
    } else {
        verve_config::APP_NAME
    };
    let backend = OsAutoLaunchBackend::new(app_name, &exe, args)?;
    Ok(Arc::new(backend))
}

#[derive(Clone)]
pub(crate) struct SharedAutoLaunchBackend(pub(crate) Arc<dyn AutoLaunchBackend>);

impl AutoLaunchBackend for SharedAutoLaunchBackend {
    fn is_enabled(&self) -> Result<bool, SysError> {
        self.0.is_enabled()
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), SysError> {
        self.0.set_enabled(enabled)
    }

    fn is_disabled_by_os(&self) -> Result<bool, SysError> {
        self.0.is_disabled_by_os()
    }

    fn matches_expected_command(&self) -> Result<bool, SysError> {
        self.0.matches_expected_command()
    }
}

/// Loads `settings.toml` and `local.toml` for startup, recovering from corrupt files and
/// opening newer-schema files read-only instead of failing; each fallback yields a
/// [`StoreNotice`] published in [`crate::SettingsSlice::store_notices`].
pub(super) fn load_settings_for_startup(
    config_manager: &ConfigManager,
) -> Result<LoadedSettings, CoreError> {
    if verve_sync::recover_interrupted_restore(config_manager)? {
        tracing::warn!("recovered an interrupted backup restore from the local safety snapshot");
    }
    let (syncable, syncable_notice) = config_manager.load_syncable_or_recover()?;
    let (local, local_notice) = config_manager.load_local_or_recover()?;
    let notices: Vec<StoreNotice> = syncable_notice.into_iter().chain(local_notice).collect();
    for notice in &notices {
        tracing::warn!(file = %notice.file, kind = ?notice.kind, "configuration store fallback at startup");
    }
    Ok(LoadedSettings {
        syncable,
        local,
        store_notices: notices,
    })
}

/// Configuration domains loaded at startup by [`load_settings_for_startup`].
pub(crate) struct LoadedSettings {
    pub(crate) syncable: SyncableConfig,
    pub(crate) local: LocalMachineConfig,
    pub(crate) store_notices: Vec<StoreNotice>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_launch_args_always_include_autostart_and_coordinate_silent_flag() {
        assert_eq!(auto_launch_args(false), &["--autostart"]);
        assert_eq!(auto_launch_args(true), &["--autostart", "--silent"]);
    }
}
