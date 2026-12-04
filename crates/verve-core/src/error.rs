//! Domain errors emitted by [`crate::AppCoordinator`] and [`crate::CommandBus`].

use thiserror::Error;
use verve_compiler::CompileDiagnostic;
use verve_config::ConfigError;
use verve_kernel::KernelError;
use verve_sync::SyncError;
use verve_sys::SysError;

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

    /// Remote subscription fetch, response header, or YAML validation error.
    #[error("subscription error: {0}")]
    Subscription(String),

    /// Geo database (GeoIP / GeoSite / ASN) download or verification failed.
    #[error("geo data error: {0}")]
    GeoData(String),

    /// Caller-supplied command parameter failed validation.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// TUN mode was requested but the running kernel reports that its TUN device is not up
    /// (for example missing privileges or a conflicting TUN adapter).
    #[error("{0}")]
    TunUnavailable(String),

    /// Coordinator command channel or reply channel closed before completing the request.
    #[error("coordinator command channel closed")]
    ChannelClosed,
}
