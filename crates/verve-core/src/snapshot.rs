//! Lock-free sliced [`AppSnapshot`] projection and [`SnapshotStore`] broadcaster.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use verve_compiler::{CompileDiagnostic, IgnoredFieldChange, StageLog};
use verve_config::{LocalMachineConfig, ProfileEntry, ProfileUsage, StoreNotice, SyncableConfig};
use verve_kernel::{
    ClosedConnectionInfo, ConnectionInfo, ControlEndpoint, LogEntry, ProxyGroup, ProxyMode,
    ProxyNode, ProxyProviderInfo, RuleEntry, RuleProviderInfo, TrafficSample,
};
use verve_kernel_mihomo::MihomoBinaryResolution;
use verve_sync::LocalSafetySnapshot;

use crate::connection_stats::ConnectionStatsSnapshot;
use crate::error::{CoreError, TunUnavailableReason};
use crate::exit_ip::ExitIpInfo;
use crate::geo::GeoDataState;
use crate::service_ipc::ServiceErrorKind;
use crate::subscription::FetchDiagnostics;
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

/// Typed classification of why the installed `verve-service` daemon requires repair or reinstallation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDriftReason {
    /// Installed `verve-service` version or IPC protocol version differs from the app.
    VersionMismatch,
    /// The resolved Mihomo kernel binary resides outside the service's configured `--trusted-dir` allowlist.
    BinaryOutsideTrustedDirs,
    /// The resolved Mihomo kernel binary resides in a user-writable directory, but no `--allow-sha256` pin is configured.
    UnpinnedUserWritableBinary,
    /// The resolved Mihomo kernel binary's SHA-256 digest changed after the service was installed/pinned.
    KernelDigestChanged,
    /// Peer SID / owner authorization failed when connecting to `verve-service`.
    OwnerSidMismatch,
}

/// Structured machine-readable classification of an active runtime fault in [`RuntimeSlice`].
///
/// Decouples headless `verve-core` diagnostics from UI presentation and locale strings so desktop
/// surfaces (alert banners, title-bar health indicators, tooltips, tray state, and Overview)
/// never parse raw English error messages.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RuntimeFaultCode {
    /// Privileged service requires repair or reinstallation (version/policy/auth mismatch).
    ServiceNeedsRepair {
        /// Underlying service error classification.
        kind: ServiceErrorKind,
        /// Specific policy, version, digest, or owner drift reason when diagnosed.
        #[serde(default)]
        drift_reason: Option<ServiceDriftReason>,
    },
    /// Service Mode is enabled, but `verve-service` is unreachable or timed out.
    ServiceUnavailable {
        /// Underlying service error classification.
        kind: ServiceErrorKind,
    },
    /// Kernel exited unexpectedly and automatic crash recovery is in progress.
    KernelRecoveryRestarting {
        /// One-based restart attempt within the crash window.
        attempt: u32,
        /// Maximum automatic restart attempts before giving up.
        max_attempts: u32,
    },
    /// Kernel crashed too often within the crash window; automatic restarts stopped.
    KernelRecoveryGaveUp {
        /// Total crashes counted in the crash window (`0` for permanent start errors).
        crashes: u32,
    },
    /// No active profile is selected to compile or launch the kernel.
    NoActiveProfile,
    /// No usable Mihomo executable could be found.
    KernelBinaryNotFound,
    /// Configured `mixed-port` is unavailable or already bound by another process/reservation.
    PortInUse {
        /// Conflicting TCP port number.
        port: u16,
    },
    /// Profile or override compilation failed.
    CompileFailed,
    /// TUN mode was requested, but Mihomo could not bring up the TUN device.
    TunUnavailable {
        /// Actionable TUN failure reason.
        reason: TunUnavailableReason,
    },
    /// OS system proxy takeover or restore failed.
    SystemProxyFailed,
    /// First-start geo database download failed and the kernel is not running.
    GeoDataFailed,
    /// Generic kernel lifecycle or runtime failure.
    KernelFailed,
}

/// Actionable recovery command recommended for a [`RuntimeFault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    /// Install, repair, or restart the privileged `verve-service` daemon.
    RepairService,
    /// Switch from Service Mode back to Direct Mode (for example on a portable install moved to a new host).
    SwitchToDirectMode,
    /// Restart the supervised proxy kernel.
    RestartKernel,
    /// Start the supervised proxy kernel.
    StartKernel,
    /// Open Settings → Network & Takeover (Service Mode section).
    OpenServiceSettings,
    /// Open Settings → Kernel & Overrides.
    OpenKernelSettings,
    /// Open Settings → Network & Takeover (ports & proxy settings).
    OpenNetworkSettings,
    /// Navigate to the Profiles page.
    OpenProfiles,
}

/// Structured runtime fault with recommended recovery actions and optional raw diagnostic detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeFault {
    /// Machine-readable fault category.
    pub code: RuntimeFaultCode,
    /// Optional raw technical diagnostic detail for troubleshooting and fallback display.
    #[serde(default)]
    pub detail: Option<String>,
    /// Recommended primary recovery button action, if any.
    #[serde(default)]
    pub primary_action: Option<RecoveryAction>,
    /// Recommended secondary navigation/recovery button action, if any.
    #[serde(default)]
    pub secondary_action: Option<RecoveryAction>,
}

impl RuntimeFault {
    /// Derives a structured [`RuntimeFault`] directly from a typed [`CoreError`].
    pub fn from_core_error(err: &CoreError) -> Self {
        match err {
            CoreError::NoActiveProfile => Self {
                code: RuntimeFaultCode::NoActiveProfile,
                detail: None,
                primary_action: Some(RecoveryAction::OpenProfiles),
                secondary_action: None,
            },
            CoreError::KernelBinaryNotFound => Self {
                code: RuntimeFaultCode::KernelBinaryNotFound,
                detail: None,
                primary_action: Some(RecoveryAction::OpenKernelSettings),
                secondary_action: None,
            },
            CoreError::PortInUse { port, detail } => Self {
                code: RuntimeFaultCode::PortInUse { port: *port },
                detail: Some(detail.clone()),
                primary_action: Some(RecoveryAction::OpenNetworkSettings),
                secondary_action: Some(RecoveryAction::RestartKernel),
            },
            CoreError::Compile(diag) => Self {
                code: RuntimeFaultCode::CompileFailed,
                detail: Some(diag.to_string()),
                primary_action: Some(RecoveryAction::OpenProfiles),
                secondary_action: Some(RecoveryAction::OpenKernelSettings),
            },
            CoreError::TunUnavailable(reason) => Self::from_tun_unavailable(*reason),
            CoreError::ServiceUnavailable { kind, detail } => {
                if kind.needs_service_repair() {
                    Self::service_needs_repair(*kind, Some(detail.clone()))
                } else {
                    Self::service_unavailable(*kind, Some(detail.clone()))
                }
            }
            CoreError::Sys(verve_sys::SysError::Proxy(detail)) => Self {
                code: RuntimeFaultCode::SystemProxyFailed,
                detail: Some(detail.clone()),
                primary_action: Some(RecoveryAction::OpenNetworkSettings),
                secondary_action: Some(RecoveryAction::RestartKernel),
            },
            CoreError::GeoData(detail) => Self {
                code: RuntimeFaultCode::GeoDataFailed,
                detail: Some(detail.clone()),
                primary_action: Some(RecoveryAction::StartKernel),
                secondary_action: Some(RecoveryAction::OpenKernelSettings),
            },
            CoreError::Kernel(verve_kernel::KernelError::ServiceIpc { kind, message }) => {
                if kind.needs_service_repair() {
                    Self::service_needs_repair(*kind, Some(message.clone()))
                } else if matches!(
                    kind,
                    ServiceErrorKind::Unreachable | ServiceErrorKind::Timeout
                ) {
                    Self::service_unavailable(*kind, Some(message.clone()))
                } else {
                    Self::kernel_failed(Some(err.to_string()))
                }
            }
            CoreError::Kernel(verve_kernel::KernelError::ServiceUnavailable) => {
                Self::service_unavailable(ServiceErrorKind::Unreachable, Some(err.to_string()))
            }
            other => Self::kernel_failed(Some(other.to_string())),
        }
    }

    /// Constructs a [`RuntimeFault`] for a [`TunUnavailableReason`].
    pub const fn from_tun_unavailable(reason: TunUnavailableReason) -> Self {
        let (primary, secondary) = match reason {
            TunUnavailableReason::InsufficientPrivileges
            | TunUnavailableReason::ServiceNotInstalled
            | TunUnavailableReason::ServiceNeedsRepair => (
                Some(RecoveryAction::RepairService),
                Some(RecoveryAction::OpenServiceSettings),
            ),
            TunUnavailableReason::DeviceCreationFailed => (
                Some(RecoveryAction::RestartKernel),
                Some(RecoveryAction::OpenKernelSettings),
            ),
        };
        Self {
            code: RuntimeFaultCode::TunUnavailable { reason },
            detail: None,
            primary_action: primary,
            secondary_action: secondary,
        }
    }

    /// Constructs a [`RuntimeFault`] indicating that `verve-service` requires repair/reinstall.
    pub fn service_needs_repair(kind: ServiceErrorKind, detail: Option<String>) -> Self {
        let drift_reason = match kind {
            ServiceErrorKind::Unauthorized => Some(ServiceDriftReason::OwnerSidMismatch),
            _ => None,
        };
        Self::service_needs_repair_with_drift(kind, drift_reason, detail)
    }

    /// Constructs a [`RuntimeFault`] indicating that `verve-service` requires repair/reinstall
    /// with an explicit typed [`ServiceDriftReason`].
    pub fn service_needs_repair_with_drift(
        kind: ServiceErrorKind,
        drift_reason: Option<ServiceDriftReason>,
        detail: Option<String>,
    ) -> Self {
        Self {
            code: RuntimeFaultCode::ServiceNeedsRepair { kind, drift_reason },
            detail: clean_optional_detail(detail),
            primary_action: Some(RecoveryAction::RepairService),
            secondary_action: Some(RecoveryAction::OpenServiceSettings),
        }
    }

    /// Constructs a [`RuntimeFault`] indicating that `verve-service` is unavailable in Service Mode.
    pub fn service_unavailable(kind: ServiceErrorKind, detail: Option<String>) -> Self {
        Self {
            code: RuntimeFaultCode::ServiceUnavailable { kind },
            detail: clean_optional_detail(detail),
            primary_action: Some(RecoveryAction::RepairService),
            secondary_action: Some(RecoveryAction::OpenServiceSettings),
        }
    }

    /// Constructs a generic kernel lifecycle [`RuntimeFault`].
    pub fn kernel_failed(detail: Option<String>) -> Self {
        Self {
            code: RuntimeFaultCode::KernelFailed,
            detail: clean_optional_detail(detail),
            primary_action: Some(RecoveryAction::RestartKernel),
            secondary_action: Some(RecoveryAction::OpenKernelSettings),
        }
    }

    /// Fallback derivation when only a raw `last_error` string was published (for example by
    /// legacy callers or UI tests seeding `RuntimeSlice::last_error` directly).
    pub fn from_raw_message(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(reason) = TunUnavailableReason::parse_message(trimmed) {
            return Some(Self::from_tun_unavailable(reason));
        }
        if trimmed == CoreError::NoActiveProfile.to_string() {
            return Some(Self::from_core_error(&CoreError::NoActiveProfile));
        }
        if trimmed == CoreError::KernelBinaryNotFound.to_string() {
            return Some(Self::from_core_error(&CoreError::KernelBinaryNotFound));
        }
        if trimmed == CoreError::Kernel(verve_kernel::KernelError::ServiceUnavailable).to_string() {
            return Some(Self::service_unavailable(
                ServiceErrorKind::Unreachable,
                Some(trimmed.to_owned()),
            ));
        }
        Some(Self::kernel_failed(Some(trimmed.to_owned())))
    }
}

fn clean_optional_detail(detail: Option<String>) -> Option<String> {
    detail.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Typed classification of the last supervised kernel exit reported by `verve-service`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KernelExitKind {
    /// The kernel was stopped cleanly at Verve's explicit request (`IpcRequest::StopKernel`).
    ClientStopped,
    /// The kernel exited unexpectedly or with a diagnostic reason.
    Crashed {
        /// Diagnostic exit reason reported by `verve-service`.
        reason: String,
    },
}

impl KernelExitKind {
    /// Classifies a raw `last_exit_reason` string reported by `verve-service`.
    #[must_use]
    pub fn from_reason(reason: &str) -> Option<Self> {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case(verve_protocol::CLIENT_STOP_EXIT_REASON) {
            Some(Self::ClientStopped)
        } else {
            Some(Self::Crashed {
                reason: trimmed.to_owned(),
            })
        }
    }
}

/// In-flight kernel lifecycle transition published by [`crate::AppCoordinator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelTransitionState {
    /// No kernel start, stop, or restart transition is currently running.
    #[default]
    Idle,
    /// Kernel startup is in flight.
    Starting,
    /// Kernel stop is in flight.
    Stopping,
    /// Kernel restart is in flight.
    Restarting,
}

impl KernelTransitionState {
    /// Returns `true` when any kernel lifecycle transition is currently in flight.
    #[must_use]
    pub const fn is_busy(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// In-flight privileged `verve-service` lifecycle operation published by [`crate::AppCoordinator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceBusyAction {
    /// Probing `verve-service` IPC availability and metadata.
    Checking,
    /// Installing or repairing `verve-service` (may show an OS elevation prompt).
    Installing,
    /// Uninstalling `verve-service` (may show an OS elevation prompt).
    Uninstalling,
}

/// Outcome of the most recent WebDAV scheduled sync check or backup upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebDavSyncOutcome {
    /// A backup archive was uploaded successfully.
    Uploaded,
    /// Scheduled auto-sync compared the local syncable fingerprint and skipped uploading because
    /// the configuration was unchanged since the last backup.
    SkippedUnchanged,
    /// The backup attempt failed and scheduled auto-sync entered exponential backoff.
    Failed,
}

/// Pure in-memory projection of the most recent WebDAV sync/backup status on [`RuntimeSlice`].
///
/// Hydrated at startup from `state.db` `kv_meta` (`webdav:last_sync`) and updated after every
/// manual or scheduled WebDAV sync completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncStatus {
    /// Outcome of the latest completed sync event.
    pub outcome: WebDavSyncOutcome,
    /// Unix timestamp (seconds) of the latest sync event (upload, unchanged check, or failure).
    pub at_unix_secs: i64,
    /// Unix timestamp (seconds) of the most recent successful upload, if any.
    #[serde(default)]
    pub last_success_unix_secs: Option<i64>,
    /// Number of consecutive automatic sync failures (reset to `0` on success or unchanged skip).
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Scheduled Unix timestamp (seconds) for the next backoff retry when failing.
    #[serde(default)]
    pub next_retry_at_unix_secs: Option<i64>,
    /// URL-redacted error detail when [`Self::outcome`] is [`WebDavSyncOutcome::Failed`].
    #[serde(default)]
    pub error_redacted: Option<String>,
}

/// Shared in-memory egress IP probe state published on [`RuntimeSlice`].
///
/// Never persisted to disk; marked `stale = true` by the coordinator whenever routing state
/// (node selection, proxy mode, System Proxy/TUN, kernel lifecycle, or active profile) changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitIpState {
    /// Most recent successful egress IP lookup result.
    pub info: ExitIpInfo,
    /// `true` when routing state changed since [`Self::info`] was probed.
    pub stale: bool,
}

/// Runtime kernel status, routing mode, and active endpoint summary slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSlice {
    /// Monotonic revision for this slice.
    pub revision: Revision,
    /// Process lifetime that owns connection IDs.
    #[serde(default)]
    pub kernel_generation: u64,
    /// Active global routing mode.
    pub proxy_mode: ProxyMode,
    /// Whether the supervised proxy kernel process is currently running.
    pub kernel_running: bool,
    /// In-flight kernel lifecycle transition (`Idle`, `Starting`, `Stopping`, `Restarting`).
    #[serde(default)]
    pub kernel_transition: KernelTransitionState,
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
    /// Whether the active raw profile defines provider DNS policies (`dns.proxy-server-nameserver`
    /// or `dns.nameserver-policy`), surfaced when DNS override is enabled.
    #[serde(default)]
    pub active_profile_has_dns_policy: bool,
    /// Combined HTTP/SOCKS5 inbound listening port (`mixed-port`).
    pub mixed_port: u16,
    /// Whether the host OS proxy currently routes through Verve (read back from the OS, not the
    /// persisted intent in `SyncableConfig::system_proxy_enabled`).
    pub system_proxy_enabled: bool,
    /// Whether the running kernel actually has its TUN device up (confirmed via the kernel
    /// control plane, not the persisted intent in `SyncableConfig::tun_enabled`).
    pub tun_enabled: bool,
    /// `true` while the coordinator is verifying that Mihomo brought up the TUN adapter.
    #[serde(default)]
    pub tun_verifying: bool,
    /// User-supplied system proxy bypass entries that the host OS proxy cannot express and are
    /// therefore ignored when applying the takeover (for example IPv6 CIDR on Windows).
    #[serde(default)]
    pub sysproxy_bypass_dropped: Vec<String>,
    /// Active control-plane IPC endpoint, if configured.
    pub control_endpoint: Option<ControlEndpoint>,
    /// Last probed availability status of the privileged `verve-service` daemon.
    pub service_status: ServiceStatus,
    /// In-flight `verve-service` check, install/repair, or uninstall operation, if any.
    #[serde(default)]
    pub service_busy: Option<ServiceBusyAction>,
    /// Semantic version string reported by `verve-service` during the most recent v2 handshake.
    #[serde(default)]
    pub service_version: Option<String>,
    /// `true` when the service daemon reported a protocol/version mismatch, untrusted binary
    /// policy rejection, or peer auth failure requiring Repair / Reinstall.
    #[serde(default)]
    pub service_needs_repair: bool,
    /// Specific drift classification explaining why [`Self::service_needs_repair`] is set.
    #[serde(default)]
    pub service_drift_reason: Option<ServiceDriftReason>,
    /// `true` when running in portable mode (`.portable` marker present next to executable).
    #[serde(default)]
    pub portable_mode: bool,
    /// Structured error classification from the most recent service probe or IPC failure.
    #[serde(default)]
    pub service_error_kind: Option<ServiceErrorKind>,
    /// Whether the connected `verve-service` advertises in-place runtime staging (`StageRuntime`).
    #[serde(default)]
    pub service_supports_staging: bool,
    /// Diagnostic exit reason reported by `verve-service` for its last supervised kernel exit.
    #[serde(default)]
    pub service_last_exit_reason: Option<String>,
    /// Typed classification of [`Self::service_last_exit_reason`] distinguishing clean client
    /// stops from unexpected kernel crashes.
    #[serde(default)]
    pub service_last_exit: Option<KernelExitKind>,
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
    /// `true` while an encrypted WebDAV snapshot upload is in flight.
    #[serde(default)]
    pub webdav_backing_up: bool,
    /// In-memory projection of the most recent WebDAV sync / backup outcome and retry schedule.
    #[serde(default)]
    pub webdav_sync_status: Option<WebDavSyncStatus>,
    /// Most recent `pre-restore-*` local safety snapshot available for one-click Undo Restore
    /// (in-memory projection hydrated from `backups/` at startup and updated after restores).
    #[serde(default)]
    pub latest_undo_restore_snapshot: Option<LocalSafetySnapshot>,
    /// Most recent on-demand egress IP lookup result and staleness flag (in-memory only).
    #[serde(default)]
    pub exit_ip: Option<ExitIpState>,
    /// `true` while an on-demand egress IP lookup is in flight.
    #[serde(default)]
    pub exit_ip_loading: bool,
    /// Latest egress IP lookup error message, if the most recent probe failed (in-memory only).
    #[serde(default)]
    pub exit_ip_error: Option<String>,
    /// Non-`None` when live reload or compilation failed while the kernel was running, so the
    /// kernel fell back to (or kept) the previous valid configuration (`last_known_good.yaml`).
    /// Cleared on the next successful config apply, kernel start/restart, or stop.
    #[serde(default)]
    pub running_previous_revision: Option<String>,
    /// Scoped kernel lifecycle/configuration fault (start, restart, compile, port, service IPC).
    #[serde(default)]
    pub kernel_fault: Option<RuntimeFault>,
    /// Scoped TUN device availability/privilege fault.
    #[serde(default)]
    pub tun_fault: Option<RuntimeFault>,
    /// Scoped OS system proxy takeover/restore fault.
    #[serde(default)]
    pub sysproxy_fault: Option<RuntimeFault>,
    /// Most recent runtime/lifecycle error message, if any.
    pub last_error: Option<String>,
    /// Structured representation of the most recent runtime/lifecycle fault, if any.
    #[serde(default)]
    pub last_fault: Option<RuntimeFault>,
}

impl RuntimeSlice {
    /// Updates both `service_last_exit_reason` and its typed classification `service_last_exit`.
    pub fn set_service_last_exit_reason(&mut self, reason: Option<String>) {
        self.service_last_exit = reason.as_deref().and_then(KernelExitKind::from_reason);
        self.service_last_exit_reason = reason;
    }

    /// Records a typed [`CoreError`] into the matching orthogonal fault slot and refreshes
    /// `last_fault` / `last_error`.
    pub fn set_core_error(&mut self, err: &CoreError) {
        let fault = RuntimeFault::from_core_error(err);
        self.set_fault(fault, err.to_string());
    }

    /// Records a structured [`RuntimeFault`] into the matching orthogonal fault slot together with
    /// its canonical diagnostic message.
    pub fn set_fault(&mut self, fault: RuntimeFault, message: String) {
        match fault.code {
            RuntimeFaultCode::TunUnavailable { .. } => self.set_tun_fault(fault, message),
            RuntimeFaultCode::SystemProxyFailed => self.set_sysproxy_fault(fault, message),
            _ => self.set_kernel_fault(fault, message),
        }
    }

    /// Records a kernel-domain fault without clobbering orthogonal TUN or system proxy faults.
    pub fn set_kernel_fault(&mut self, fault: RuntimeFault, message: String) {
        self.kernel_fault = Some(fault);
        self.sync_primary_fault(Some(message));
    }

    /// Records a TUN-domain fault without clobbering orthogonal kernel or system proxy faults.
    pub fn set_tun_fault(&mut self, fault: RuntimeFault, message: String) {
        let promoted = self.kernel_fault.is_none();
        self.tun_fault = Some(fault);
        self.sync_primary_fault(promoted.then_some(message));
    }

    /// Records a system-proxy-domain fault without clobbering orthogonal kernel or TUN faults.
    pub fn set_sysproxy_fault(&mut self, fault: RuntimeFault, message: String) {
        let promoted = self.kernel_fault.is_none() && self.tun_fault.is_none();
        self.sysproxy_fault = Some(fault);
        self.sync_primary_fault(promoted.then_some(message));
    }

    /// Clears only the kernel-domain fault, preserving active TUN or system proxy faults.
    pub fn clear_kernel_fault(&mut self) {
        self.kernel_fault = None;
        self.sync_primary_fault(None);
    }

    /// Clears only the TUN-domain fault, preserving active kernel or system proxy faults.
    pub fn clear_tun_fault(&mut self) {
        self.tun_fault = None;
        // Also clear legacy unslotted `last_error`/`last_fault` if it held a TUN diagnostic.
        if self.kernel_fault.is_none()
            && self.sysproxy_fault.is_none()
            && (matches!(
                self.last_fault.as_ref().map(|f| &f.code),
                Some(RuntimeFaultCode::TunUnavailable { .. })
            ) || self
                .last_error
                .as_deref()
                .is_some_and(|e| TunUnavailableReason::parse_message(e).is_some()))
        {
            self.last_fault = None;
            self.last_error = None;
        } else {
            self.sync_primary_fault(None);
        }
    }

    /// Clears only the system-proxy-domain fault, preserving active kernel or TUN faults.
    pub fn clear_sysproxy_fault(&mut self) {
        self.sysproxy_fault = None;
        self.sync_primary_fault(None);
    }

    /// Clears all orthogonal fault slots along with `last_error` and `last_fault`.
    pub fn clear_all_faults(&mut self) {
        self.kernel_fault = None;
        self.tun_fault = None;
        self.sysproxy_fault = None;
        self.last_error = None;
        self.last_fault = None;
    }

    /// Clears the kernel-domain fault (and any unslotted legacy `last_error`), while preserving
    /// any active orthogonal TUN or system proxy fault.
    pub fn clear_error(&mut self) {
        self.clear_kernel_fault();
    }

    fn sync_primary_fault(&mut self, explicit_message: Option<String>) {
        let primary = self
            .kernel_fault
            .clone()
            .or_else(|| self.tun_fault.clone())
            .or_else(|| self.sysproxy_fault.clone());
        match primary {
            Some(fault) => {
                let message = explicit_message.unwrap_or_else(|| fault_summary_message(&fault));
                self.last_fault = Some(fault);
                self.last_error = Some(message);
            }
            None => {
                self.last_fault = None;
                self.last_error = None;
            }
        }
    }

    /// Returns `true` when Service Mode is enabled, the kernel is stopped, and `verve-service` is
    /// currently unreachable or timed out (requiring service install/repair rather than a plain
    /// kernel restart).
    #[must_use]
    pub fn is_service_unavailable_in_service_mode(&self, service_mode_enabled: bool) -> bool {
        service_mode_enabled
            && !self.kernel_running
            && matches!(self.service_status, ServiceStatus::Unavailable { .. })
            && matches!(
                self.service_error_kind,
                Some(ServiceErrorKind::Unreachable | ServiceErrorKind::Timeout)
            )
    }

    /// Projects the single highest-priority active [`RuntimeFault`] for UI banners, title-bar
    /// indicators, tooltips, and tray state.
    ///
    /// Precedence:
    /// 1. `service_needs_repair`
    /// 2. Service Mode enabled while `verve-service` is unreachable/timed out
    /// 3. Active crash recovery (`Restarting` / `GaveUp`)
    /// 4. Typed `last_fault` (or fallback derived from `last_error`)
    /// 5. `GeoDataState::Failed` while kernel is not running
    #[must_use]
    pub fn active_fault(&self, service_mode_enabled: bool) -> Option<RuntimeFault> {
        let raw_err = clean_optional_detail(self.last_error.clone());
        if self.service_needs_repair {
            let kind = self
                .service_error_kind
                .unwrap_or(ServiceErrorKind::Internal);
            let detail = raw_err.or_else(|| match &self.service_status {
                ServiceStatus::Unavailable { reason } => clean_optional_detail(reason.clone()),
                _ => None,
            });
            let drift_reason = self.service_drift_reason.or(match kind {
                ServiceErrorKind::Unauthorized => Some(ServiceDriftReason::OwnerSidMismatch),
                _ => None,
            });
            return Some(RuntimeFault::service_needs_repair_with_drift(
                kind,
                drift_reason,
                detail,
            ));
        }

        if self.is_service_unavailable_in_service_mode(service_mode_enabled) {
            let kind = self
                .service_error_kind
                .unwrap_or(ServiceErrorKind::Unreachable);
            let detail = match &self.service_status {
                ServiceStatus::Unavailable { reason } => clean_optional_detail(reason.clone()),
                _ => None,
            }
            .or(raw_err);
            let mut fault = RuntimeFault::service_unavailable(kind, detail);
            if self.portable_mode {
                fault.secondary_action = Some(RecoveryAction::SwitchToDirectMode);
            }
            return Some(fault);
        }

        match &self.kernel_recovery {
            KernelRecoveryState::Restarting {
                attempt,
                max_attempts,
                reason,
                ..
            } => {
                return Some(RuntimeFault {
                    code: RuntimeFaultCode::KernelRecoveryRestarting {
                        attempt: *attempt,
                        max_attempts: *max_attempts,
                    },
                    detail: raw_err.or_else(|| clean_optional_detail(Some(reason.clone()))),
                    primary_action: Some(RecoveryAction::RestartKernel),
                    secondary_action: Some(RecoveryAction::OpenKernelSettings),
                });
            }
            KernelRecoveryState::GaveUp { crashes, reason } => {
                return Some(RuntimeFault {
                    code: RuntimeFaultCode::KernelRecoveryGaveUp { crashes: *crashes },
                    detail: raw_err.or_else(|| clean_optional_detail(Some(reason.clone()))),
                    primary_action: Some(RecoveryAction::RestartKernel),
                    secondary_action: Some(RecoveryAction::OpenKernelSettings),
                });
            }
            KernelRecoveryState::Idle => {}
        }

        if let Some(mut fault) = self
            .kernel_fault
            .clone()
            .or_else(|| self.tun_fault.clone())
            .or_else(|| self.sysproxy_fault.clone())
            .or_else(|| self.last_fault.clone())
        {
            if self.portable_mode
                && matches!(fault.code, RuntimeFaultCode::ServiceUnavailable { .. })
            {
                fault.secondary_action = Some(RecoveryAction::SwitchToDirectMode);
            }
            return Some(fault);
        }

        if let Some(err) = raw_err.as_deref()
            && let Some(fault) = RuntimeFault::from_raw_message(err)
        {
            return Some(fault);
        }

        if !self.kernel_running
            && let GeoDataState::Failed { message } = &self.geo_data
        {
            return Some(RuntimeFault {
                code: RuntimeFaultCode::GeoDataFailed,
                detail: clean_optional_detail(Some(message.clone())),
                primary_action: Some(RecoveryAction::StartKernel),
                secondary_action: Some(RecoveryAction::OpenKernelSettings),
            });
        }

        None
    }

    /// Returns `true` when an active profile is configured and the kernel is cleanly stopped with
    /// no active fault, crash recovery, or in-flight geo database download.
    #[must_use]
    pub fn is_cleanly_stopped(&self, service_mode_enabled: bool) -> bool {
        !self.kernel_running
            && self.active_profile_id.is_some()
            && self.active_fault(service_mode_enabled).is_none()
            && !matches!(self.geo_data, GeoDataState::Downloading { .. })
    }
}

impl Default for RuntimeSlice {
    fn default() -> Self {
        let defaults = SyncableConfig::default();
        Self {
            revision: 0,
            proxy_mode: ProxyMode::Rule,
            kernel_generation: 0,
            kernel_running: false,
            kernel_transition: KernelTransitionState::Idle,
            kernel_pid: None,
            kernel_version: None,
            kernel_started_at_unix_secs: None,
            active_profile_id: None,
            active_profile_name: None,
            active_profile_has_dns_policy: false,
            mixed_port: defaults.mixed_port,
            system_proxy_enabled: false,
            tun_enabled: false,
            tun_verifying: false,
            sysproxy_bypass_dropped: Vec::new(),
            control_endpoint: None,
            service_status: ServiceStatus::Unknown,
            service_busy: None,
            service_version: None,
            service_needs_repair: false,
            service_drift_reason: None,
            portable_mode: false,
            service_error_kind: None,
            service_supports_staging: false,
            service_last_exit_reason: None,
            service_last_exit: None,
            service_restart_count: 0,
            kernel_binary: MihomoBinaryResolution::NotFound,
            update: UpdateRuntimeState::default(),
            kernel_recovery: KernelRecoveryState::Idle,
            sysproxy_guard_paused: false,
            geo_data: GeoDataState::Idle,
            webdav_backing_up: false,
            webdav_sync_status: None,
            latest_undo_restore_snapshot: None,
            exit_ip: None,
            exit_ip_loading: false,
            exit_ip_error: None,
            running_previous_revision: None,
            kernel_fault: None,
            tun_fault: None,
            sysproxy_fault: None,
            last_error: None,
            last_fault: None,
        }
    }
}

fn fault_summary_message(fault: &RuntimeFault) -> String {
    if let RuntimeFaultCode::TunUnavailable { reason } = fault.code {
        return reason.to_string();
    }
    if let Some(detail) = fault
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return detail.to_owned();
    }
    match fault.code {
        RuntimeFaultCode::NoActiveProfile => CoreError::NoActiveProfile.to_string(),
        RuntimeFaultCode::KernelBinaryNotFound => CoreError::KernelBinaryNotFound.to_string(),
        RuntimeFaultCode::PortInUse { port } => format!("mixed_port {port} is unavailable"),
        RuntimeFaultCode::CompileFailed => "configuration compilation failed".to_owned(),
        RuntimeFaultCode::TunUnavailable { reason } => reason.to_string(),
        RuntimeFaultCode::SystemProxyFailed => "system proxy error".to_owned(),
        RuntimeFaultCode::GeoDataFailed => "geo database download failed".to_owned(),
        RuntimeFaultCode::ServiceNeedsRepair { .. } => {
            "verve-service requires repair or reinstallation".to_owned()
        }
        RuntimeFaultCode::ServiceUnavailable { .. } => "verve-service is unavailable".to_owned(),
        RuntimeFaultCode::KernelRecoveryRestarting {
            attempt,
            max_attempts,
        } => format!("kernel exited unexpectedly; restarting ({attempt}/{max_attempts})"),
        RuntimeFaultCode::KernelRecoveryGaveUp { crashes } => {
            format!("kernel automatic restart stopped after {crashes} crashes")
        }
        RuntimeFaultCode::KernelFailed => "kernel error".to_owned(),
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

pub(crate) fn is_builtin_proxy_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_uppercase().as_str(),
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE"
    )
}

/// Ordered routing dependencies of a node, independent of latency and health updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRoute(Vec<(String, Option<String>)>);

impl ProxiesSlice {
    /// Resolves a concrete node and its dialers, rejecting cycles and unknown selections.
    pub fn probe_route(&self, node: &str) -> Option<ProbeRoute> {
        let mut path = Vec::new();
        let mut current = node;
        for _ in 0..32 {
            if current.trim().is_empty() || path.iter().any(|(name, _)| name == current) {
                return None;
            }
            if is_builtin_proxy_name(current) {
                if path.is_empty() {
                    return None;
                }
                path.push((current.to_owned(), None));
                return Some(ProbeRoute(path));
            }
            if let Some(group) = self.groups.iter().find(|g| g.name == current) {
                if path.is_empty() {
                    return None;
                }
                path.push((current.to_owned(), None));
                current = group.now.as_deref()?;
            } else {
                let proxy = self.nodes.get(current)?;
                path.push((current.to_owned(), Some(proxy.protocol.clone())));
                match proxy
                    .dialer_proxy
                    .as_deref()
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(next) => current = next,
                    None => return Some(ProbeRoute(path)),
                }
            }
        }
        None
    }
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
    /// Sanitized route-fallback diagnostics from the failed fetch attempt, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<FetchDiagnostics>,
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
    /// Subscriptions paused for rollback or inbound review, awaiting a successful manual refresh.
    #[serde(default)]
    pub paused_subscription_ids: BTreeSet<String>,
    /// Profile IDs currently undergoing an in-flight remote subscription refresh.
    #[serde(default)]
    pub refreshing_profile_ids: BTreeSet<String>,
    /// Most recent failed refresh per remote profile ID (cleared on the next successful refresh,
    /// URL change, or deletion). Drives the scheduler's exponential retry backoff.
    #[serde(default)]
    pub refresh_failures: BTreeMap<String, ProfileRefreshFailure>,
    /// In-memory sanitized fetch diagnostics for the most recent import or refresh of each
    /// remote profile (never persisted to `settings.toml`, cleared on URL change or deletion).
    #[serde(default)]
    pub last_fetch_diagnostics: BTreeMap<String, FetchDiagnostics>,
    /// Whether global declarative Merge (`overrides/global.merge.yaml`) is enabled.
    pub global_merge_enabled: bool,
    /// Whether global JS script (`overrides/global.script.js`) is enabled.
    pub global_script_enabled: bool,
    /// Ordered runtime rules for local previews, shared across snapshot revisions.
    #[serde(skip)]
    pub compiled_rules: Option<std::sync::Arc<verve_config::rule_preview::CompiledRules>>,
    /// Enabled global quick rules. Settings retain the complete ordered list by scope.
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
    /// Structured app-controlled field edits attempted by overrides during the most recent compile run.
    #[serde(default)]
    pub ignored_changes: Vec<IgnoredFieldChange>,
}

/// Per-provider refresh state published in [`ActivitySlice::rule_provider_updates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RuleProviderUpdateState {
    /// A refresh request for this rule provider is currently in flight.
    Updating,
    /// The most recent refresh attempt for this rule provider failed.
    Failed {
        /// Human-readable error detail for tooltip inspection.
        message: String,
    },
}

/// Aggregate progress of an in-flight `UpdateAllProviders(ProviderKind::Rule)` batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuleProviderBatchProgress {
    /// Number of rule providers finished (succeeded or failed) in the active batch.
    pub completed: usize,
    /// Total number of rule providers scheduled in the active batch.
    pub total: usize,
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
    /// Monotonic revision bumped whenever `connection_stats` changes.
    #[serde(default)]
    pub connection_stats_rev: Revision,
    /// Monotonic revision bumped whenever `rules` or `rule_providers` changes.
    #[serde(default)]
    pub rules_rev: Revision,
    /// Monotonic revision bumped whenever `logs` changes.
    #[serde(default)]
    pub logs_rev: Revision,
    /// Kernel process lifetime recorded when the connection stream opened.
    #[serde(default)]
    pub connection_generation: u64,
    /// Snapshot of currently tracked active connections.
    #[serde(with = "serde_arc")]
    pub connections: Arc<Vec<ConnectionInfo>>,
    /// Bounded ring buffer of recently closed connections ordered oldest-to-newest (default cap 200).
    #[serde(default, with = "serde_arc")]
    pub closed_connections: Arc<VecDeque<ClosedConnectionInfo>>,
    /// Session-scoped per-process and per-domain traffic aggregation snapshot.
    #[serde(default, with = "serde_arc")]
    pub connection_stats: Arc<ConnectionStatsSnapshot>,
    /// Active routing rules loaded in the kernel.
    #[serde(with = "serde_arc")]
    pub rules: Arc<Vec<RuleEntry>>,
    /// Registered external rule providers.
    #[serde(with = "serde_arc")]
    pub rule_providers: Arc<Vec<RuleProviderInfo>>,
    /// In-memory per-provider refresh state (`Updating` / `Failed`) keyed by provider name.
    #[serde(default)]
    pub rule_provider_updates: BTreeMap<String, RuleProviderUpdateState>,
    /// In-memory progress of an active bulk rule-provider update batch, if any.
    #[serde(default)]
    pub rule_provider_batch: Option<RuleProviderBatchProgress>,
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
    /// Global hotkey registration failures reported by the latest OS synchronization
    /// (startup, backup restore, or manual save). In-memory only; never persisted.
    #[serde(default)]
    pub hotkey_registration_errors: Vec<verve_sys::HotkeyRegistrationError>,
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
            let prev = &next.runtime;
            let changed = prev.kernel_running != slice.kernel_running
                || prev.kernel_pid != slice.kernel_pid
                || prev.kernel_started_at_unix_secs != slice.kernel_started_at_unix_secs;
            slice.kernel_generation = prev.kernel_generation + u64::from(changed);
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
            if !Arc::ptr_eq(&prev.connection_stats, &slice.connection_stats) {
                slice.connection_stats_rev += 1;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_fault_prioritizes_service_recovery_and_maps_recovery_actions() {
        let mut rt = RuntimeSlice::default();
        assert!(rt.active_fault(false).is_none());
        assert!(!rt.is_cleanly_stopped(false));

        // Cleanly stopped requires an active profile and no fault.
        rt.active_profile_id = Some("main".into());
        assert!(rt.is_cleanly_stopped(false));

        // Typed PortInUse fault recommends Network Settings first.
        rt.set_core_error(&CoreError::PortInUse {
            port: 7897,
            detail: "(127.0.0.1:7897): address in use".into(),
        });
        assert!(!rt.is_cleanly_stopped(false));
        let port_fault = rt.active_fault(false).expect("port fault active");
        assert_eq!(port_fault.code, RuntimeFaultCode::PortInUse { port: 7897 });
        assert_eq!(
            port_fault.primary_action,
            Some(RecoveryAction::OpenNetworkSettings)
        );

        // Unreachable service overrides lower-priority faults only when Service Mode is enabled.
        rt.service_status = ServiceStatus::Unavailable {
            reason: Some("os error 2".into()),
        };
        rt.service_error_kind = Some(ServiceErrorKind::Unreachable);
        assert_eq!(
            rt.active_fault(false).map(|f| f.code),
            Some(RuntimeFaultCode::PortInUse { port: 7897 })
        );
        let svc_fault = rt
            .active_fault(true)
            .expect("service unavailable fault active in Service Mode");
        assert_eq!(
            svc_fault.code,
            RuntimeFaultCode::ServiceUnavailable {
                kind: ServiceErrorKind::Unreachable,
            }
        );
        assert_eq!(
            svc_fault.primary_action,
            Some(RecoveryAction::RepairService)
        );

        // service_needs_repair outranks everything else regardless of service_mode_enabled.
        rt.service_needs_repair = true;
        rt.service_error_kind = Some(ServiceErrorKind::Unauthorized);
        let repair_fault = rt.active_fault(false).expect("repair fault active");
        assert_eq!(
            repair_fault.code,
            RuntimeFaultCode::ServiceNeedsRepair {
                kind: ServiceErrorKind::Unauthorized,
                drift_reason: Some(ServiceDriftReason::OwnerSidMismatch),
            }
        );
        assert_eq!(
            repair_fault.primary_action,
            Some(RecoveryAction::RepairService)
        );

        // Clearing errors and service flags restores cleanly-stopped state.
        rt.service_needs_repair = false;
        rt.service_status = ServiceStatus::Available { running_pid: None };
        rt.service_error_kind = None;
        rt.clear_error();
        assert!(rt.active_fault(true).is_none());
        assert!(rt.is_cleanly_stopped(true));
    }

    #[test]
    fn from_core_error_maps_service_ipc_and_tun_and_profile_errors() {
        let no_profile = RuntimeFault::from_core_error(&CoreError::NoActiveProfile);
        assert_eq!(no_profile.code, RuntimeFaultCode::NoActiveProfile);
        assert_eq!(
            no_profile.primary_action,
            Some(RecoveryAction::OpenProfiles)
        );

        let no_bin = RuntimeFault::from_core_error(&CoreError::KernelBinaryNotFound);
        assert_eq!(no_bin.code, RuntimeFaultCode::KernelBinaryNotFound);
        assert_eq!(
            no_bin.primary_action,
            Some(RecoveryAction::OpenKernelSettings)
        );

        let tun_priv = RuntimeFault::from_core_error(&CoreError::TunUnavailable(
            TunUnavailableReason::InsufficientPrivileges,
        ));
        assert_eq!(
            tun_priv.code,
            RuntimeFaultCode::TunUnavailable {
                reason: TunUnavailableReason::InsufficientPrivileges,
            }
        );
        assert_eq!(tun_priv.primary_action, Some(RecoveryAction::RepairService));

        let ipc_untrusted = RuntimeFault::from_core_error(&CoreError::Kernel(
            verve_kernel::KernelError::ServiceIpc {
                kind: ServiceErrorKind::UntrustedBinary,
                message: "not in allowlist".into(),
            },
        ));
        assert_eq!(
            ipc_untrusted.code,
            RuntimeFaultCode::ServiceNeedsRepair {
                kind: ServiceErrorKind::UntrustedBinary,
                drift_reason: None,
            }
        );
        assert_eq!(
            ipc_untrusted.primary_action,
            Some(RecoveryAction::RepairService)
        );
    }

    #[test]
    fn scoped_fault_slots_isolate_kernel_tun_and_sysproxy_domains() {
        let mut rt = RuntimeSlice::default();
        rt.set_core_error(&CoreError::Sys(verve_sys::SysError::Proxy(
            "WinINET busy".into(),
        )));
        rt.set_core_error(&CoreError::TunUnavailable(
            TunUnavailableReason::DeviceCreationFailed,
        ));
        rt.set_core_error(&CoreError::PortInUse {
            port: 7897,
            detail: "in use".into(),
        });

        assert_eq!(
            rt.active_fault(false).map(|f| f.code),
            Some(RuntimeFaultCode::PortInUse { port: 7897 })
        );

        rt.clear_kernel_fault();
        assert_eq!(
            rt.active_fault(false).map(|f| f.code),
            Some(RuntimeFaultCode::TunUnavailable {
                reason: TunUnavailableReason::DeviceCreationFailed,
            })
        );

        rt.clear_tun_fault();
        assert_eq!(
            rt.active_fault(false).map(|f| f.code),
            Some(RuntimeFaultCode::SystemProxyFailed)
        );

        rt.clear_sysproxy_fault();
        assert!(rt.active_fault(false).is_none());
        assert!(rt.last_error.is_none());
        assert!(rt.last_fault.is_none());
    }

    #[test]
    fn kernel_exit_kind_classifies_client_stop_and_crash_reasons() {
        assert_eq!(KernelExitKind::from_reason(""), None);
        assert_eq!(KernelExitKind::from_reason("   "), None);
        assert_eq!(
            KernelExitKind::from_reason(verve_protocol::CLIENT_STOP_EXIT_REASON),
            Some(KernelExitKind::ClientStopped)
        );
        assert_eq!(
            KernelExitKind::from_reason("STOPPED BY CLIENT REQUEST"),
            Some(KernelExitKind::ClientStopped)
        );
        assert_eq!(
            KernelExitKind::from_reason("signal 9"),
            Some(KernelExitKind::Crashed {
                reason: "signal 9".into(),
            })
        );

        let mut rt = RuntimeSlice::default();
        rt.set_service_last_exit_reason(Some(verve_protocol::CLIENT_STOP_EXIT_REASON.into()));
        assert_eq!(rt.service_last_exit, Some(KernelExitKind::ClientStopped));
        rt.set_service_last_exit_reason(None);
        assert_eq!(rt.service_last_exit, None);
    }
}
