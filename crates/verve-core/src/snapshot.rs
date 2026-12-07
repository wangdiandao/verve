//! Lock-free sliced [`AppSnapshot`] projection and [`SnapshotStore`] broadcaster.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use verve_compiler::{CompileDiagnostic, StageLog};
use verve_config::{LocalMachineConfig, ProfileEntry, ProfileUsage, StoreNotice, SyncableConfig};
use verve_kernel::{
    ClosedConnectionInfo, ConnectionInfo, ControlEndpoint, LogEntry, ProxyGroup, ProxyMode,
    ProxyNode, ProxyProviderInfo, RuleEntry, RuleProviderInfo, TrafficSample,
};
use verve_kernel_mihomo::MihomoBinaryResolution;

use crate::geo::GeoDataState;
use crate::service_ipc::ServiceErrorKind;
use crate::updater::UpdateRuntimeState;

mod serde_arc {
    use std::sync::Arc;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, T>(value: &Arc<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        (**value).serialize(serializer)
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Arc<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        T::deserialize(deserializer).map(Arc::new)
    }
}

/// Monotonically increasing per-domain slice revision counter.
pub type Revision = u64;

/// Default broadcast channel capacity for [`DomainDirtyEvent`] notifications.
const DIRTY_BROADCAST_CAPACITY: usize = 256;

/// Identifies one of the six independent state domains in [`AppSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DomainKind {
    /// Runtime lifecycle, routing mode, and active profile summary slice.
    Runtime,
    /// High-frequency throughput, cumulative traffic, and memory telemetry slice.
    Telemetry,
    /// Proxy groups, outbound nodes, and proxy providers slice.
    Proxies,
    /// Profile registry, subscription usages, and compile diagnostics slice.
    Profiles,
    /// Active connections, routing rules, rule providers, and logs slice.
    Activity,
    /// Persisted syncable and local machine configuration slice.
    Settings,
}

/// Notification emitted whenever a specific [`DomainKind`] slice advances its [`Revision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainDirtyEvent {
    /// Domain slice that changed.
    pub domain: DomainKind,
    /// New revision of the mutated domain slice.
    pub revision: Revision,
}

/// Reachability and runtime status of the privileged `verve-service` daemon.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServiceStatus {
    /// Service availability has not been probed yet.
    #[default]
    Unknown,
    /// Service IPC daemon responded to a status query.
    Available {
        /// PID of the kernel currently supervised by the service, if running.
        running_pid: Option<u32>,
    },
    /// Service IPC daemon is not installed, not running, or unreachable.
    Unavailable {
        /// Diagnostic error detail from the most recent probe, if available.
        reason: Option<String>,
    },
}

/// Automatic crash-recovery state of the supervised kernel after an unexpected exit.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KernelRecoveryState {
    /// No crash recovery is pending.
    #[default]
    Idle,
    /// The kernel exited unexpectedly and an automatic restart is scheduled.
    Restarting {
        /// One-based restart attempt within the current crash window.
        attempt: u32,
        /// Maximum automatic restarts within the crash window before giving up.
        max_attempts: u32,
        /// Unix timestamp (seconds) when the restart is attempted.
        retry_at_unix_secs: i64,
        /// Why the kernel was lost.
        reason: String,
    },
    /// The kernel crashed too often within the crash window; automatic restarts stopped until
    /// the user starts the kernel again or changes the configuration.
    GaveUp {
        /// Crashes counted within the crash window.
        crashes: u32,
        /// Why the kernel was lost the last time.
        reason: String,
    },
}

/// Runtime kernel status, routing mode, and active endpoint summary slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Active global routing mode.
    pub proxy_mode: ProxyMode,
    /// Whether the supervised proxy kernel process is currently running.
    pub kernel_running: bool,
    /// OS process ID of the running kernel, if active.
    pub kernel_pid: Option<u32>,
    /// Version string reported by the running kernel, if queried.
    pub kernel_version: Option<String>,
    /// Unix timestamp (in seconds) when the running kernel started, if active.
    pub kernel_started_at_unix_secs: Option<i64>,
    /// Identifier of the currently active profile, if selected.
    pub active_profile_id: Option<String>,
    /// Display name of the currently active profile, if selected.
    pub active_profile_name: Option<String>,
    /// Combined HTTP/SOCKS5 inbound listening port (`mixed-port`).
    pub mixed_port: u16,
    /// Whether the host OS proxy currently routes through Verve (read back from the OS, not the
    /// persisted intent in `SyncableConfig::system_proxy_enabled`).
    pub system_proxy_enabled: bool,
    /// Whether the running kernel actually has its TUN device up (confirmed via the kernel
    /// control plane, not the persisted intent in `SyncableConfig::tun_enabled`).
    pub tun_enabled: bool,
    /// User-supplied system proxy bypass entries that the host OS proxy cannot express and are
    /// therefore ignored when applying the takeover (for example IPv6 CIDR on Windows).
    #[serde(default)]
    pub sysproxy_bypass_dropped: Vec<String>,
    /// Active control-plane IPC endpoint, if configured.
    pub control_endpoint: Option<ControlEndpoint>,
    /// Last probed availability status of the privileged `verve-service` daemon.
    pub service_status: ServiceStatus,
    /// Semantic version string reported by `verve-service` during the most recent v2 handshake.
    #[serde(default)]
    pub service_version: Option<String>,
    /// `true` when the service daemon reported a protocol/version mismatch, untrusted binary
    /// policy rejection, or peer auth failure requiring Repair / Reinstall.
    #[serde(default)]
    pub service_needs_repair: bool,
    /// Structured error classification from the most recent service probe or IPC failure.
    #[serde(default)]
    pub service_error_kind: Option<ServiceErrorKind>,
    /// Whether the connected `verve-service` advertises in-place runtime staging (`StageRuntime`).
    #[serde(default)]
    pub service_supports_staging: bool,
    /// Diagnostic exit reason reported by `verve-service` for its last supervised kernel exit.
    #[serde(default)]
    pub service_last_exit_reason: Option<String>,
    /// Cumulative restart count reported by `verve-service`.
    #[serde(default)]
    pub service_restart_count: u32,
    /// Resolved Mihomo kernel executable path and discovery source tier.
    #[serde(default)]
    pub kernel_binary: MihomoBinaryResolution,
    /// In-app release update check, download progress, and installer readiness state.
    #[serde(default)]
    pub update: UpdateRuntimeState,
    /// Automatic restart state after an unexpected kernel exit.
    #[serde(default)]
    pub kernel_recovery: KernelRecoveryState,
    /// `true` when the System Proxy Guard stopped re-applying Verve's takeover because another
    /// application kept changing the OS proxy; toggling System Proxy resumes it.
    #[serde(default)]
    pub sysproxy_guard_paused: bool,
    /// First-start geo database download progress or failure.
    #[serde(default)]
    pub geo_data: GeoDataState,
    /// Non-`None` when live reload or compilation failed while the kernel was running, so the
    /// kernel fell back to (or kept) the previous valid configuration (`last_known_good.yaml`).
    /// Cleared on the next successful config apply, kernel start/restart, or stop.
    #[serde(default)]
    pub running_previous_revision: Option<String>,
    /// Most recent runtime/lifecycle error message, if any.
    pub last_error: Option<String>,
}

impl Default for RuntimeSlice {
    fn default() -> Self {
        let defaults = SyncableConfig::default();
        Self {
            revision: 0,
            proxy_mode: ProxyMode::Rule,
            kernel_running: false,
            kernel_pid: None,
            kernel_version: None,
            kernel_started_at_unix_secs: None,
            active_profile_id: None,
            active_profile_name: None,
            mixed_port: defaults.mixed_port,
            system_proxy_enabled: false,
            tun_enabled: false,
            sysproxy_bypass_dropped: Vec::new(),
            control_endpoint: None,
            service_status: ServiceStatus::Unknown,
            service_version: None,
            service_needs_repair: false,
            service_error_kind: None,
            service_supports_staging: false,
            service_last_exit_reason: None,
            service_restart_count: 0,
            kernel_binary: MihomoBinaryResolution::NotFound,
            update: UpdateRuntimeState::default(),
            kernel_recovery: KernelRecoveryState::Idle,
            sysproxy_guard_paused: false,
            geo_data: GeoDataState::Idle,
            running_previous_revision: None,
            last_error: None,
        }
    }
}

/// High-frequency throughput, memory, and traffic history ring buffer slice.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TelemetrySlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Latest uplink throughput in bytes per second.
    pub upload_bps: u64,
    /// Latest downlink throughput in bytes per second.
    pub download_bps: u64,
    /// Cumulative uploaded bytes reported by the kernel.
    pub total_upload_bytes: u64,
    /// Cumulative downloaded bytes reported by the kernel.
    pub total_download_bytes: u64,
    /// Latest in-use kernel memory footprint in bytes.
    pub memory_bytes: u64,
    /// Bounded ring buffer of recent traffic samples ordered oldest-to-newest.
    pub traffic_history: VecDeque<TrafficSample>,
}

/// Proxy groups, outbound nodes, and external proxy providers slice.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProxiesSlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Ordered proxy groups exposed by the kernel.
    pub groups: Vec<ProxyGroup>,
    /// All known proxy nodes keyed by unique node name.
    pub nodes: BTreeMap<String, ProxyNode>,
    /// Registered external proxy providers.
    pub providers: Vec<ProxyProviderInfo>,
    /// Nodes with a latency probe in flight; each leaves the set when its result arrives.
    #[serde(default)]
    pub delay_testing: BTreeSet<String>,
}

/// Last failed remote subscription refresh attempt for one profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRefreshFailure {
    /// Human-readable error from the failed fetch, validation, or reload.
    pub message: String,
    /// Unix timestamp (seconds) of the failed attempt.
    pub failed_at_unix_secs: i64,
    /// Number of consecutive failed attempts since the last success (`>= 1`).
    pub consecutive_failures: u32,
}

/// Profile registry, subscription usage metadata, and compile diagnostic slice.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProfilesSlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Registered local and remote profiles.
    pub profiles: Vec<ProfileEntry>,
    /// Persisted subscription traffic and expiration metadata keyed by profile ID.
    pub usages: BTreeMap<String, ProfileUsage>,
    /// Identifier of the currently active profile, if selected.
    pub active_profile_id: Option<String>,
    /// Profile IDs currently undergoing an in-flight remote subscription refresh.
    #[serde(default)]
    pub refreshing_profile_ids: BTreeSet<String>,
    /// Most recent failed refresh per remote profile ID (cleared on the next successful refresh,
    /// URL change, or deletion). Drives the scheduler's exponential retry backoff.
    #[serde(default)]
    pub refresh_failures: BTreeMap<String, ProfileRefreshFailure>,
    /// Whether global declarative Merge (`overrides/global.merge.yaml`) is enabled.
    pub global_merge_enabled: bool,
    /// Whether global JS script (`overrides/global.script.js`) is enabled.
    pub global_script_enabled: bool,
    /// Declarative quick rules prepended ahead of profile rules.
    #[serde(default)]
    pub quick_rules: Vec<String>,
    /// Structured compile or preflight diagnostic from the most recent failed activation.
    pub last_compile_diagnostic: Option<CompileDiagnostic>,
    /// All structured compile or preflight diagnostics from the most recent compile run.
    #[serde(default)]
    pub last_compile_diagnostics: Vec<CompileDiagnostic>,
    /// Overrides that failed and were skipped during the most recent compile run (the
    /// configuration was still produced and applied without them).
    #[serde(default)]
    pub last_compile_skipped: Vec<CompileDiagnostic>,
    /// Stage and JS console logs captured during the most recent compile run.
    #[serde(default)]
    pub last_compile_logs: Vec<StageLog>,
}

/// Active connections, closed connection history, routing rules, rule providers,
/// and bounded log buffer slice.
///
/// Each collection is stored behind an [`Arc`] with a dedicated sub-field revision counter
/// (`connections_rev`, `closed_connections_rev`, `rules_rev`, `logs_rev`) so high-frequency
/// mutations to one collection never deep-clone unrelated large collections such as 10,000+ rules.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActivitySlice {
    /// Monotonic revision for this slice (bumped on any activity mutation).
    pub revision: Revision,
    /// Monotonic revision bumped whenever `connections` changes.
    #[serde(default)]
    pub connections_rev: Revision,
    /// Monotonic revision bumped whenever `closed_connections` changes.
    #[serde(default)]
    pub closed_connections_rev: Revision,
    /// Monotonic revision bumped whenever `rules` or `rule_providers` changes.
    #[serde(default)]
    pub rules_rev: Revision,
    /// Monotonic revision bumped whenever `logs` changes.
    #[serde(default)]
    pub logs_rev: Revision,
    /// Snapshot of currently tracked active connections.
    #[serde(with = "serde_arc")]
    pub connections: Arc<Vec<ConnectionInfo>>,
    /// Bounded ring buffer of recently closed connections ordered oldest-to-newest (default cap 200).
    #[serde(default, with = "serde_arc")]
    pub closed_connections: Arc<VecDeque<ClosedConnectionInfo>>,
    /// Active routing rules loaded in the kernel.
    #[serde(with = "serde_arc")]
    pub rules: Arc<Vec<RuleEntry>>,
    /// Registered external rule providers.
    #[serde(with = "serde_arc")]
    pub rule_providers: Arc<Vec<RuleProviderInfo>>,
    /// Bounded ring buffer of recent kernel log entries ordered oldest-to-newest.
    #[serde(with = "serde_arc")]
    pub logs: Arc<VecDeque<LogEntry>>,
}

/// Persisted syncable and machine-local configuration domain slice.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SettingsSlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Cross-device syncable configuration (`settings.toml`).
    pub syncable: SyncableConfig,
    /// Machine-local configuration (`local.toml`).
    pub local: LocalMachineConfig,
    /// Startup notices about `settings.toml` / `local.toml` that were recovered from a backup
    /// or opened read-only because a newer Verve wrote them.
    #[serde(default)]
    pub store_notices: Vec<StoreNotice>,
}

/// Immutable root snapshot composed of six independently versioned `Arc` domain slices.
#[derive(Debug, Clone, Default)]
pub struct AppSnapshot {
    /// Runtime lifecycle, mode, and active profile summary.
    pub runtime: Arc<RuntimeSlice>,
    /// Live throughput, memory, and traffic history.
    pub telemetry: Arc<TelemetrySlice>,
    /// Proxy groups, nodes, and proxy providers.
    pub proxies: Arc<ProxiesSlice>,
    /// Profile registry, usages, and compile diagnostics.
    pub profiles: Arc<ProfilesSlice>,
    /// Active connections, rules, rule providers, and logs.
    pub activity: Arc<ActivitySlice>,
    /// Syncable and machine-local configuration.
    pub settings: Arc<SettingsSlice>,
}

/// Lock-free readable store publishing sliced [`AppSnapshot`] updates and [`DomainDirtyEvent`]s.
#[derive(Debug)]
pub struct SnapshotStore {
    inner: ArcSwap<AppSnapshot>,
    write_lock: Mutex<()>,
    dirty_tx: broadcast::Sender<DomainDirtyEvent>,
}

impl Default for SnapshotStore {
    fn default() -> Self {
        Self::new(AppSnapshot::default())
    }
}

impl SnapshotStore {
    /// Creates a new [`SnapshotStore`] seeded with `initial`.
    pub fn new(initial: AppSnapshot) -> Self {
        let (dirty_tx, _) = broadcast::channel(DIRTY_BROADCAST_CAPACITY);
        Self {
            inner: ArcSwap::from_pointee(initial),
            write_lock: Mutex::new(()),
            dirty_tx,
        }
    }

    /// Returns a lock-free strong reference to the current [`AppSnapshot`].
    pub fn snapshot(&self) -> Arc<AppSnapshot> {
        self.inner.load_full()
    }

    /// Subscribes to per-domain dirty notifications emitted after each slice publication.
    pub fn subscribe(&self) -> broadcast::Receiver<DomainDirtyEvent> {
        self.dirty_tx.subscribe()
    }

    /// Mutates only [`RuntimeSlice`], increments its revision, preserves the other five `Arc`
    /// slice pointers, and broadcasts [`DomainKind::Runtime`].
    pub fn publish_runtime(&self, mutate: impl FnOnce(&mut RuntimeSlice)) -> Revision {
        self.publish_domain(DomainKind::Runtime, |next| {
            let mut slice = (*next.runtime).clone();
            mutate(&mut slice);
            let rev = next.runtime.revision + 1;
            slice.revision = rev;
            next.runtime = Arc::new(slice);
            rev
        })
    }

    /// Mutates only [`TelemetrySlice`], increments its revision, preserves the other five `Arc`
    /// slice pointers, and broadcasts [`DomainKind::Telemetry`].
    pub fn publish_telemetry(&self, mutate: impl FnOnce(&mut TelemetrySlice)) -> Revision {
        self.publish_domain(DomainKind::Telemetry, |next| {
            let mut slice = (*next.telemetry).clone();
            mutate(&mut slice);
            let rev = next.telemetry.revision + 1;
            slice.revision = rev;
            next.telemetry = Arc::new(slice);
            rev
        })
    }

    /// Mutates only [`ProxiesSlice`], increments its revision, preserves the other five `Arc`
    /// slice pointers, and broadcasts [`DomainKind::Proxies`].
    pub fn publish_proxies(&self, mutate: impl FnOnce(&mut ProxiesSlice)) -> Revision {
        self.publish_domain(DomainKind::Proxies, |next| {
            let mut slice = (*next.proxies).clone();
            mutate(&mut slice);
            let rev = next.proxies.revision + 1;
            slice.revision = rev;
            next.proxies = Arc::new(slice);
            rev
        })
    }

    /// Mutates only [`ProfilesSlice`], increments its revision, preserves the other five `Arc`
    /// slice pointers, and broadcasts [`DomainKind::Profiles`].
    pub fn publish_profiles(&self, mutate: impl FnOnce(&mut ProfilesSlice)) -> Revision {
        self.publish_domain(DomainKind::Profiles, |next| {
            let mut slice = (*next.profiles).clone();
            mutate(&mut slice);
            let rev = next.profiles.revision + 1;
            slice.revision = rev;
            next.profiles = Arc::new(slice);
            rev
        })
    }

    /// Mutates only [`ActivitySlice`], increments its revision and any changed sub-field revisions,
    /// preserves untouched `Arc` collections and the other five `Arc` slice pointers, and broadcasts
    /// [`DomainKind::Activity`].
    pub fn publish_activity(&self, mutate: impl FnOnce(&mut ActivitySlice)) -> Revision {
        self.publish_domain(DomainKind::Activity, |next| {
            let prev = Arc::clone(&next.activity);
            let mut slice = (*prev).clone();
            mutate(&mut slice);

            if !Arc::ptr_eq(&prev.connections, &slice.connections) {
                slice.connections_rev += 1;
            }
            if !Arc::ptr_eq(&prev.closed_connections, &slice.closed_connections) {
                slice.closed_connections_rev += 1;
            }
            if !Arc::ptr_eq(&prev.rules, &slice.rules)
                || !Arc::ptr_eq(&prev.rule_providers, &slice.rule_providers)
            {
                slice.rules_rev += 1;
            }
            if !Arc::ptr_eq(&prev.logs, &slice.logs) {
                slice.logs_rev += 1;
            }

            let rev = prev.revision + 1;
            slice.revision = rev;
            next.activity = Arc::new(slice);
            rev
        })
    }

    /// Mutates only [`SettingsSlice`], increments its revision, preserves the other five `Arc`
    /// slice pointers, and broadcasts [`DomainKind::Settings`].
    pub fn publish_settings(&self, mutate: impl FnOnce(&mut SettingsSlice)) -> Revision {
        self.publish_domain(DomainKind::Settings, |next| {
            let mut slice = (*next.settings).clone();
            mutate(&mut slice);
            let rev = next.settings.revision + 1;
            slice.revision = rev;
            next.settings = Arc::new(slice);
            rev
        })
    }

    fn publish_domain(
        &self,
        domain: DomainKind,
        update: impl FnOnce(&mut AppSnapshot) -> Revision,
    ) -> Revision {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = (*self.inner.load_full()).clone();
        let revision = update(&mut next);
        self.commit_and_notify(next, domain, revision)
    }

    fn commit_and_notify(
        &self,
        next: AppSnapshot,
        domain: DomainKind,
        revision: Revision,
    ) -> Revision {
        self.inner.store(Arc::new(next));
        let _ = self.dirty_tx.send(DomainDirtyEvent { domain, revision });
        revision
    }
}
