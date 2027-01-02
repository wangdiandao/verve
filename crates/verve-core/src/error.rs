//! Domain errors emitted by [`crate::AppCoordinator`] and [`crate::CommandBus`].

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use verve_compiler::CompileDiagnostic;
use verve_config::ConfigError;
use verve_kernel::{KernelError, ServiceErrorKind};
use verve_sync::SyncError;
use verve_sys::SysError;

/// Common prefix of the canonical English error emitted when TUN is requested but not up.
pub const TUN_UNAVAILABLE_PREFIX: &str =
    "TUN mode is enabled but Mihomo could not create the TUN device";

/// Actionable reason why Mihomo failed to bring up the TUN virtual interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunUnavailableReason {
    /// Neither the privileged `verve-service` daemon nor process elevation is active.
    InsufficientPrivileges,
    /// Process or service has privileges, yet Mihomo still failed to create the TUN device
    /// (for example due to a conflicting VPN adapter or driver).
    DeviceCreationFailed,
    /// Privileged `verve-service` is not installed or not running and the process is unprivileged.
    ServiceNotInstalled,
    /// Privileged `verve-service` is installed but requires repair or reinstallation before TUN can run.
    ServiceNeedsRepair,
}

impl TunUnavailableReason {
    /// Returns the canonical English diagnostic message for logs and headless snapshots.
    pub const fn as_message(self) -> &'static str {
        match self {
            Self::InsufficientPrivileges => {
                "TUN mode is enabled but Mihomo could not create the TUN device: it requires the Verve Privileged Service (install it in Settings) or running Verve with administrator/root privileges"
            }
            Self::DeviceCreationFailed => {
                "TUN mode is enabled but Mihomo could not create the TUN device; check the kernel log for the TUN error (for example a conflicting TUN adapter, VPN, or driver)"
            }
            Self::ServiceNotInstalled => {
                "TUN mode is enabled but Mihomo could not create the TUN device: Verve Privileged Service is not installed or running (install the service or run Verve with administrator privileges)"
            }
            Self::ServiceNeedsRepair => {
                "TUN mode is enabled but Mihomo could not create the TUN device: Verve Privileged Service requires repair or reinstallation before enabling TUN"
            }
        }
    }

    /// Recognizes a canonical [`TunUnavailableReason`] message stored in `RuntimeSlice::last_error`.
    pub fn parse_message(message: &str) -> Option<Self> {
        let trimmed = message.trim();
        if trimmed == Self::InsufficientPrivileges.as_message() {
            Some(Self::InsufficientPrivileges)
        } else if trimmed == Self::DeviceCreationFailed.as_message() {
            Some(Self::DeviceCreationFailed)
        } else if trimmed == Self::ServiceNotInstalled.as_message() {
            Some(Self::ServiceNotInstalled)
        } else if trimmed == Self::ServiceNeedsRepair.as_message() {
            Some(Self::ServiceNeedsRepair)
        } else {
            None
        }
    }
}

impl fmt::Display for TunUnavailableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_message())
    }
}

/// Errors produced by core orchestration, configuration compilation, and kernel control.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Persistence, validation, or SQLite state error from `verve-config`.
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),

    /// Layered configuration compilation or kernel preflight failed.
    #[error("profile compilation failed: {0}")]
    Compile(#[from] CompileDiagnostic),

    /// Proxy kernel process supervision or IPC control-plane error.
    #[error("kernel error: {0}")]
    Kernel(#[from] KernelError),

    /// OS integration error (system proxy takeover, tray, single-instance, or auto-launch).
    #[error("system integration error: {0}")]
    Sys(#[from] SysError),

    /// Backup encryption, archive validation, or WebDAV synchronization error.
    #[error("sync error: {0}")]
    Sync(#[from] SyncError),

    /// Application update check failed.
    #[error("update check error: {0}")]
    UpdateCheck(String),

    /// On-demand egress IP lookup failed.
    #[error("exit IP lookup error: {0}")]
    ExitIp(String),

    /// Diagnostic preview, redaction, ZIP bundle, or log export error.
    #[error("diagnostics error: {0}")]
    Diagnostics(String),

    /// Requested profile identifier does not exist in `SyncableConfig`.
    #[error("profile `{0}` not found")]
    ProfileNotFound(String),

    /// Operation requires an active profile, but none is selected.
    #[error("no active profile is selected")]
    NoActiveProfile,

    /// No usable Mihomo executable could be located.
    #[error("mihomo kernel binary could not be located")]
    KernelBinaryNotFound,

    /// A compatibility report was rejected because the executable changed or failed required checks.
    #[error("Mihomo compatibility check expired")]
    KernelCheckExpired,

    /// Remote subscription fetch, response header, or YAML validation error.
    #[error("subscription error: {0}")]
    Subscription(String),

    /// Subscription URL is already imported under an existing remote profile.
    #[error("subscription URL is already imported as profile `{name}`")]
    DuplicateSubscription {
        /// Existing profile identifier matching the duplicate URL.
        profile_id: String,
        /// Existing profile display name matching the duplicate URL.
        name: String,
    },

    /// Geo database (GeoIP / GeoSite / ASN) download or verification failed.
    #[error("geo data error: {0}")]
    GeoData(String),

    /// The subscription or its compilation inputs changed since preview.
    #[error("subscription preview expired")]
    PreviewExpired,

    /// A subscription or its inbound definitions changed during review.
    #[error("subscription inbound review changed")]
    InboundReviewChanged,

    /// Caller-supplied command parameter failed validation.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Configured local inbound port (`mixed-port`) is already bound or reserved by the OS.
    #[error("mixed_port {port} is unavailable or already in use {detail}")]
    PortInUse {
        /// Conflicting TCP port number.
        port: u16,
        /// Bind address and OS error detail.
        detail: String,
    },

    /// Privileged `verve-service` is unreachable, incompatible, or rejected authorization.
    #[error("privileged service unavailable ({kind:?}): {detail}")]
    ServiceUnavailable {
        /// Structured service error classification.
        kind: ServiceErrorKind,
        /// Human-readable diagnostic detail.
        detail: String,
    },

    /// TUN mode was requested but the running kernel reports that its TUN device is not up
    /// (for example missing privileges or a conflicting TUN adapter).
    #[error("{0}")]
    TunUnavailable(TunUnavailableReason),

    /// Coordinator command channel or reply channel closed before completing the request.
    #[error("coordinator command channel closed")]
    ChannelClosed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tun_unavailable_reason_messages_round_trip() {
        for reason in [
            TunUnavailableReason::InsufficientPrivileges,
            TunUnavailableReason::DeviceCreationFailed,
            TunUnavailableReason::ServiceNotInstalled,
            TunUnavailableReason::ServiceNeedsRepair,
        ] {
            let text = reason.to_string();
            assert!(text.starts_with(TUN_UNAVAILABLE_PREFIX));
            assert_eq!(TunUnavailableReason::parse_message(&text), Some(reason));
            assert_eq!(
                TunUnavailableReason::parse_message(&format!("  {text}\n")),
                Some(reason)
            );
        }
        assert_eq!(
            TunUnavailableReason::parse_message("Mihomo exited unexpectedly with code 1"),
            None
        );
    }
}
