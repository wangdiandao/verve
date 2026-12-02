//! Versioned local IPC protocol contract shared between `verve-app` (`verve-core`) and
//! `verve-service`.
//!
//! # Wire Framing
//!
//! Every message on the wire is a single length-prefixed frame:
//!
//! ```text
//! +------------------------+----------------------------------------+
//! | payload_len (u32 LE)   | postcard payload (payload_len bytes)   |
//! +------------------------+----------------------------------------+
//!   4 bytes (FRAME_HEADER_LEN)   1..=MAX_FRAME_SIZE bytes
//! ```
//!
//! - The 4-byte header is an unsigned 32-bit little-endian integer encoding the byte length of
//!   the immediately following `postcard` payload.
//! - Payloads larger than [`MAX_FRAME_SIZE`] (`65_536` bytes) are rejected on both encode and
//!   decode with [`ProtocolError::FrameTooLarge`].
//! - Decoding requires exact framing: truncated headers/payloads yield
//!   [`ProtocolError::TruncatedFrame`], and extra bytes either after the frame or unconsumed
//!   inside the declared payload yield [`ProtocolError::TrailingBytes`].
//!
//! # Protocol Version Compatibility (`v1` -> `v2`)
//!
//! `postcard` serializes enums by zero-based variant declaration order (varint) and structs in
//! field declaration order.
//!
//! - [`IpcRequest::Handshake`] (discriminant `0`, `{ client_proto_ver: u16 }`) and
//!   [`IpcResponse::Error`] (discriminant `5`, `{ code, message }`) are kept wire-identical
//!   between `v1` and `v2` so version negotiation across mismatched `verve-app` / `verve-service`
//!   builds cleanly yields [`ProtocolErrorCode::UnsupportedVersion`] rather than codec corruption.
//! - Protocol `v2` ([`PROTOCOL_VERSION_V2`]) adds [`IpcRequest::StageRuntime`] /
//!   [`IpcResponse::RuntimeStaged`] (discriminant `6`), service version / feature-flag / policy
//!   introspection on [`IpcResponse::HandshakeAck`], and exit diagnostics / restart counters /
//!   staged config path on [`KernelServiceStatus`].

use std::fmt;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Legacy frozen v1 wire protocol version number.
pub const PROTOCOL_VERSION_V1: u16 = 1;

/// Current v2 wire protocol version number supporting runtime staging and rich service introspection.
pub const PROTOCOL_VERSION_V2: u16 = 2;

/// Lowest wire protocol version accepted by this crate during [`negotiate_version`].
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V2;

/// Highest wire protocol version accepted by this crate during [`negotiate_version`].
pub const MAX_SUPPORTED_PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V2;

/// Current wire protocol version spoken by `verve-app` and `verve-service`.
pub const PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V2;

/// Maximum permitted payload length (in bytes) for a single IPC frame (`64 KiB`).
pub const MAX_FRAME_LEN: usize = 64 * 1024;

/// Maximum permitted payload size (in bytes) for a single IPC frame.
///
/// Alias of [`MAX_FRAME_LEN`].
pub const MAX_FRAME_SIZE: usize = MAX_FRAME_LEN;

/// Maximum total byte budget reserved for [`IpcResponse::StderrTail`] payloads (`48 KiB`),
/// leaving safe headroom below [`MAX_FRAME_SIZE`] for postcard framing and varint overhead.
pub const MAX_STDERR_TAIL_PAYLOAD_BYTES: usize = 48 * 1024;

/// Length in bytes of the fixed little-endian `u32` frame length header (`4` bytes).
pub const FRAME_HEADER_LEN: usize = std::mem::size_of::<u32>();

/// Maximum total byte length of a single complete wire frame (`FRAME_HEADER_LEN + MAX_FRAME_SIZE`).
pub const MAX_WIRE_FRAME_SIZE: usize = FRAME_HEADER_LEN + MAX_FRAME_SIZE;

/// Canonical Windows Service Control Manager (SCM) service name for `verve-service`.
pub const WINDOWS_SERVICE_NAME: &str = "verve-service";

/// Human-readable Windows SCM display name for `verve-service`.
pub const WINDOWS_SERVICE_DISPLAY_NAME: &str = "Verve Privileged Service";

/// Legacy Windows SCM service names migrated and cleaned up during install/upgrade/uninstall.
pub const WINDOWS_LEGACY_SERVICE_NAMES: &[&str] = &["io.verve.verve-service", "VerveService"];

/// Default `verve-service` Named Pipe endpoint on Windows.
pub const WINDOWS_DEFAULT_SERVICE_ENDPOINT: &str = r"\\.\pipe\verve-service";

/// Default `verve-service` Unix Domain Socket endpoint on macOS (`/var/run` since `/` is SIP read-only).
pub const MACOS_DEFAULT_SERVICE_ENDPOINT: &str = "/var/run/verve/verve-service.sock";

/// Default `verve-service` Unix Domain Socket endpoint on Linux and other Unix systems.
pub const LINUX_DEFAULT_SERVICE_ENDPOINT: &str = "/run/verve/verve-service.sock";

/// Feature flag advertising [`IpcRequest::StageRuntime`] support.
pub const SERVICE_CAP_STAGE_RUNTIME: &str = "stage-runtime";

/// Feature flag advertising graceful kernel shutdown before forced termination.
pub const SERVICE_CAP_GRACEFUL_STOP: &str = "graceful-stop";

/// Feature flag advertising isolated service-private runtime directory staging.
pub const SERVICE_CAP_RUNTIME_ISOLATION: &str = "runtime-isolation";

/// Feature flag advertising startup orphan process verification and cleanup.
pub const SERVICE_CAP_ORPHAN_CLEANUP: &str = "orphan-cleanup";

/// Returns the default v2 feature flags advertised by `verve-service`.
pub fn default_v2_feature_flags() -> Vec<String> {
    vec![
        SERVICE_CAP_STAGE_RUNTIME.to_owned(),
        SERVICE_CAP_GRACEFUL_STOP.to_owned(),
        SERVICE_CAP_RUNTIME_ISOLATION.to_owned(),
        SERVICE_CAP_ORPHAN_CLEANUP.to_owned(),
    ]
}

/// Returns the canonical platform-native IPC endpoint for `verve-service`.
///
/// - Windows: `\\.\pipe\verve-service`
/// - macOS: `/var/run/verve/verve-service.sock`
/// - Linux / other Unix: `/run/verve/verve-service.sock`
pub fn default_service_endpoint() -> String {
    #[cfg(windows)]
    {
        WINDOWS_DEFAULT_SERVICE_ENDPOINT.to_owned()
    }
    #[cfg(target_os = "macos")]
    {
        MACOS_DEFAULT_SERVICE_ENDPOINT.to_owned()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        LINUX_DEFAULT_SERVICE_ENDPOINT.to_owned()
    }
}

/// Requests sent by `verve-app` to the privileged `verve-service` daemon.
///
/// Variant declaration order is part of the wire contract (`0..=6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcRequest {
    /// Discriminant `0`: Negotiates protocol compatibility and retrieves daemon capabilities.
    Handshake {
        /// Protocol version supported by the connecting client.
        client_proto_ver: u16,
    },
    /// Discriminant `1`: Validates and spawns a proxy kernel child process.
    StartKernel {
        /// Logical kernel identifier (for example `"mihomo"`).
        kernel_id: String,
        /// Absolute path to the kernel binary inside a trusted directory.
        bin_path: String,
        /// Absolute path to the compiled runtime configuration file.
        config_path: String,
        /// Source working directory containing non-executable runtime assets (geodata/providers).
        work_dir: String,
        /// Control plane endpoint (Named Pipe or Unix Domain Socket path).
        ctrl_endpoint: String,
    },
    /// Discriminant `2`: Stops the currently supervised kernel process, if any.
    StopKernel,
    /// Discriminant `3`: Restarts the supervised kernel process, optionally switching config path.
    RestartKernel {
        /// Optional replacement configuration path for the restarted kernel.
        config_path: Option<String>,
    },
    /// Discriminant `4`: Queries current kernel process supervision status.
    QueryStatus,
    /// Discriminant `5`: Reads up to `max_lines` recent stderr lines captured from the kernel process.
    ReadStderrTail {
        /// Maximum number of trailing lines to return.
        max_lines: u16,
    },
    /// Discriminant `6`: Stages updated config and non-executable assets into the service-private
    /// runtime directory so `verve-app` can hot-reload Mihomo via `PUT /configs?force=true`.
    StageRuntime {
        /// Source compiled configuration file path (for example `active.yaml`).
        config_path: PathBuf,
        /// Source working directory containing geodata / provider files.
        work_dir: PathBuf,
    },
}

/// Summary of the active binary allowlist and runtime isolation policy enforced by `verve-service`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServicePolicySummary {
    /// Configured trusted binary directories.
    #[serde(default)]
    pub trusted_dirs: Vec<String>,
    /// Number of explicitly pinned SHA-256 digests (`0` means non-user-writable trusted dirs are allowed without pinning).
    #[serde(default)]
    pub pinned_sha256_count: u32,
    /// Isolated service-private runtime directory used when spawning Mihomo.
    #[serde(default)]
    pub runtime_dir: Option<String>,
}

/// Responses sent by `verve-service` back to `verve-app`.
///
/// Variant declaration order is part of the wire contract (`0..=6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcResponse {
    /// Discriminant `0`: Confirms protocol compatibility and advertises daemon version,
    /// capabilities, policy summary, and any active supervised PID.
    HandshakeAck {
        /// Negotiated protocol version spoken by the daemon.
        server_proto_ver: u16,
        /// Structured capability flags advertised by this service build.
        capabilities: ServiceCapabilities,
        /// PID of an already-running supervised kernel process, if present.
        running_pid: Option<u32>,
        /// Semantic version string of the running `verve-service` binary (`CARGO_PKG_VERSION`).
        #[serde(default)]
        service_version: String,
        /// Extensible string capability tokens (for example `["stage-runtime", "graceful-stop"]`).
        #[serde(default)]
        feature_flags: Vec<String>,
        /// Active trusted-directory / SHA-256 pinning policy summary for drift detection.
        #[serde(default)]
        policy: ServicePolicySummary,
    },
    /// Discriminant `1`: Confirms that the supervised kernel process was started.
    KernelStarted {
        /// Operating system process ID of the started kernel.
        pid: u32,
        /// Active control endpoint bound by the kernel.
        ctrl_endpoint: String,
    },
    /// Discriminant `2`: Confirms that the supervised kernel process was stopped.
    Stopped,
    /// Discriminant `3`: Reports current supervision state in response to [`IpcRequest::QueryStatus`].
    Status(KernelServiceStatus),
    /// Discriminant `4`: Returns captured trailing stderr lines from the supervised kernel.
    StderrTail {
        /// Captured lines ordered oldest-to-newest.
        lines: Vec<String>,
    },
    /// Discriminant `5`: Reports a structured remote execution or validation failure.
    Error {
        /// Machine-readable protocol error classification.
        code: ProtocolErrorCode,
        /// Human-readable diagnostic message.
        message: String,
    },
    /// Discriminant `6`: Confirms runtime assets and configuration were staged into the
    /// service-private runtime directory and returns the staged paths for hot-reload.
    RuntimeStaged {
        /// Staged configuration file path inside the service-private runtime directory.
        config_path: PathBuf,
        /// Service-private runtime directory path passed to Mihomo via `-d`.
        work_dir: PathBuf,
    },
}

/// Capabilities advertised by `verve-service` during [`IpcRequest::Handshake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceCapabilities {
    /// Whether the service can supervise kernels configured for TUN mode.
    pub supports_tun: bool,
    /// Whether the service supports in-place kernel restart commands.
    pub supports_restart: bool,
    /// Whether the service retains a bounded kernel stderr ring buffer.
    pub supports_stderr_tail: bool,
    /// Whether the service supports [`IpcRequest::StageRuntime`] for isolated hot reloads.
    #[serde(default)]
    pub supports_stage_runtime: bool,
    /// Whether the service attempts graceful shutdown before forced termination.
    #[serde(default)]
    pub supports_graceful_stop: bool,
}

impl ServiceCapabilities {
    /// Returns the legacy v1 capability set.
    pub const fn v1_all() -> Self {
        Self {
            supports_tun: true,
            supports_restart: true,
            supports_stderr_tail: true,
            supports_stage_runtime: false,
            supports_graceful_stop: false,
        }
    }

    /// Returns the full set of capabilities supported by the v2 `verve-service` contract.
    pub const fn v2_all() -> Self {
        Self {
            supports_tun: true,
            supports_restart: true,
            supports_stderr_tail: true,
            supports_stage_runtime: true,
            supports_graceful_stop: true,
        }
    }
}

/// Current status of the kernel process supervised by `verve-service`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KernelServiceStatus {
    /// Whether a supervised kernel process is currently alive.
    pub running: bool,
    /// Operating system process ID when `running` is `true`.
    pub pid: Option<u32>,
    /// Active logical kernel identifier when running.
    pub kernel_id: Option<String>,
    /// Active control endpoint when running.
    pub ctrl_endpoint: Option<String>,
    /// Diagnostic reason captured from the most recent unexpected exit or stop, if any.
    #[serde(default)]
    pub last_exit_reason: Option<String>,
    /// Number of restarts performed since daemon startup.
    #[serde(default)]
    pub restart_count: u32,
    /// Path to the currently staged configuration file inside the service-private runtime dir.
    #[serde(default)]
    pub staged_config_path: Option<String>,
}

/// Convenience alias matching [`KernelServiceStatus`].
pub type KernelStatus = KernelServiceStatus;

/// Stable error codes returned in [`IpcResponse::Error`].
///
/// Variant declaration order is frozen across v1 and v2 (`0..=7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolErrorCode {
    /// Discriminant `0`: Client and server protocol versions are incompatible.
    UnsupportedVersion,
    /// Discriminant `1`: Peer credentials failed OS-level authentication checks.
    Unauthorized,
    /// Discriminant `2`: Request arguments were invalid or failed path/argument allowlist validation.
    InvalidArgument,
    /// Discriminant `3`: Target kernel binary failed trusted path or SHA-256 verification.
    UntrustedBinary,
    /// Discriminant `4`: A supervised kernel process is already running.
    AlreadyRunning,
    /// Discriminant `5`: No supervised kernel process is currently running.
    NotRunning,
    /// Discriminant `6`: Spawning or supervising the kernel process failed.
    SpawnFailed,
    /// Discriminant `7`: Unexpected internal service error.
    Internal,
}

impl ProtocolErrorCode {
    /// All [`ProtocolErrorCode`] variants ordered by their wire discriminant (`0..=7`).
    pub const ALL_V1: [Self; 8] = [
        Self::UnsupportedVersion,
        Self::Unauthorized,
        Self::InvalidArgument,
        Self::UntrustedBinary,
        Self::AlreadyRunning,
        Self::NotRunning,
        Self::SpawnFailed,
        Self::Internal,
    ];

    /// Returns the stable machine-readable snake_case identifier for this error code.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::Unauthorized => "unauthorized",
            Self::InvalidArgument => "invalid_argument",
            Self::UntrustedBinary => "untrusted_binary",
            Self::AlreadyRunning => "already_running",
            Self::NotRunning => "not_running",
            Self::SpawnFailed => "spawn_failed",
            Self::Internal => "internal",
        }
    }

    /// Returns the wire discriminant index for this error code (`0..=7`).
    pub const fn wire_discriminant(&self) -> u8 {
        match self {
            Self::UnsupportedVersion => 0,
            Self::Unauthorized => 1,
            Self::InvalidArgument => 2,
            Self::UntrustedBinary => 3,
            Self::AlreadyRunning => 4,
            Self::NotRunning => 5,
            Self::SpawnFailed => 6,
            Self::Internal => 7,
        }
    }
}

impl fmt::Display for ProtocolErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors produced while validating versions or framing IPC messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// Client protocol version is outside `[MIN_SUPPORTED_PROTOCOL_VERSION, MAX_SUPPORTED_PROTOCOL_VERSION]`.
    #[error("unsupported protocol version {client} (expected {server})")]
    VersionMismatch {
        /// Protocol version presented by the client.
        client: u16,
        /// Preferred protocol version required by the server.
        server: u16,
    },
    /// Encoded or declared payload length exceeds [`MAX_FRAME_LEN`].
    #[error("IPC frame size {len} bytes exceeds maximum {max} bytes")]
    FrameTooLarge {
        /// Actual or declared payload length in bytes.
        len: usize,
        /// Maximum allowed payload length in bytes.
        max: usize,
    },
    /// Input buffer ended before a complete frame header or payload arrived.
    #[error("truncated IPC frame: expected at least {expected} bytes, got {actual}")]
    TruncatedFrame {
        /// Minimum byte count required for the header or declared payload.
        expected: usize,
        /// Actual byte count present in the buffer.
        actual: usize,
    },
    /// Input buffer or declared payload contained unexpected trailing bytes.
    #[error("unexpected {trailing} trailing bytes after IPC frame")]
    TrailingBytes {
        /// Number of unconsumed trailing bytes.
        trailing: usize,
    },
    /// `postcard` serialization or deserialization failed.
    #[error("IPC codec error: {0}")]
    Codec(#[from] postcard::Error),
}

impl ProtocolError {
    /// Maps a local framing or negotiation error to its corresponding [`ProtocolErrorCode`].
    pub const fn error_code(&self) -> ProtocolErrorCode {
        match self {
            Self::VersionMismatch { .. } => ProtocolErrorCode::UnsupportedVersion,
            Self::FrameTooLarge { .. }
            | Self::TruncatedFrame { .. }
            | Self::TrailingBytes { .. }
            | Self::Codec(_) => ProtocolErrorCode::InvalidArgument,
        }
    }
}

/// Returns `true` if `version` is within the supported range
/// `[MIN_SUPPORTED_PROTOCOL_VERSION, MAX_SUPPORTED_PROTOCOL_VERSION]`.
pub const fn is_supported_protocol_version(version: u16) -> bool {
    version >= MIN_SUPPORTED_PROTOCOL_VERSION && version <= MAX_SUPPORTED_PROTOCOL_VERSION
}

/// Negotiates a mutually supported wire protocol version for a client presenting `client_proto_ver`.
///
/// Returns the negotiated protocol version when `client_proto_ver` lies within
/// `[MIN_SUPPORTED_PROTOCOL_VERSION, MAX_SUPPORTED_PROTOCOL_VERSION]`, or
/// [`ProtocolError::VersionMismatch`] otherwise.
pub fn negotiate_version(client_proto_ver: u16) -> Result<u16, ProtocolError> {
    if is_supported_protocol_version(client_proto_ver) {
        Ok(client_proto_ver)
    } else {
        Err(ProtocolError::VersionMismatch {
            client: client_proto_ver,
            server: MAX_SUPPORTED_PROTOCOL_VERSION,
        })
    }
}

/// Validates that `client_proto_ver` is compatible with the supported protocol versions.
///
/// Equivalent to `negotiate_version(client_proto_ver).map(|_| ())`.
pub fn check_protocol_version(client_proto_ver: u16) -> Result<(), ProtocolError> {
    negotiate_version(client_proto_ver).map(|_| ())
}

/// Encodes a 4-byte little-endian IPC frame length header after enforcing [`MAX_FRAME_SIZE`].
pub fn encode_frame_header(payload_len: usize) -> Result<[u8; FRAME_HEADER_LEN], ProtocolError> {
    if payload_len > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max: MAX_FRAME_LEN,
        });
    }
    let len_u32 = u32::try_from(payload_len).map_err(|_| ProtocolError::FrameTooLarge {
        len: payload_len,
        max: MAX_FRAME_LEN,
    })?;
    Ok(len_u32.to_le_bytes())
}

/// Parses and validates a 4-byte little-endian IPC frame header, returning the payload byte length.
///
/// Returns [`ProtocolError::FrameTooLarge`] if the declared length exceeds [`MAX_FRAME_SIZE`].
pub fn decode_frame_header(header: [u8; FRAME_HEADER_LEN]) -> Result<usize, ProtocolError> {
    let payload_len = u32::from_le_bytes(header) as usize;
    if payload_len > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge {
            len: payload_len,
            max: MAX_FRAME_LEN,
        });
    }
    Ok(payload_len)
}

/// Decodes a single `postcard` frame payload (without the 4-byte length prefix), rejecting
/// oversized payloads and any trailing bytes left unconsumed inside the payload slice.
pub fn decode_frame_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ProtocolError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max: MAX_FRAME_LEN,
        });
    }
    let (message, remaining) = postcard::take_from_bytes(payload)?;
    if !remaining.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            trailing: remaining.len(),
        });
    }
    Ok(message)
}

/// Encodes `message` as a length-prefixed `postcard` frame bounded by [`MAX_FRAME_SIZE`].
pub fn encode_frame<T: Serialize>(message: &T) -> Result<Vec<u8>, ProtocolError> {
    let payload = postcard::to_allocvec(message)?;
    let header = encode_frame_header(payload.len())?;

    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a complete single length-prefixed `postcard` frame from `buf`.
///
/// Rejects truncated headers/payloads, payloads exceeding [`MAX_FRAME_SIZE`], trailing bytes after
/// the frame, and unconsumed trailing bytes embedded inside the declared payload length.
pub fn decode_frame<T: DeserializeOwned>(buf: &[u8]) -> Result<T, ProtocolError> {
    if buf.len() < FRAME_HEADER_LEN {
        return Err(ProtocolError::TruncatedFrame {
            expected: FRAME_HEADER_LEN,
            actual: buf.len(),
        });
    }

    let header: [u8; FRAME_HEADER_LEN] = buf[..FRAME_HEADER_LEN]
        .try_into()
        .expect("slice length checked to equal FRAME_HEADER_LEN");
    let payload_len = decode_frame_header(header)?;

    let total_len = FRAME_HEADER_LEN + payload_len;
    if buf.len() < total_len {
        return Err(ProtocolError::TruncatedFrame {
            expected: total_len,
            actual: buf.len(),
        });
    }
    if buf.len() > total_len {
        return Err(ProtocolError::TrailingBytes {
            trailing: buf.len() - total_len,
        });
    }

    decode_frame_payload(&buf[FRAME_HEADER_LEN..total_len])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_golden_frame<T>(value: &T, expected_frame: &[u8])
    where
        T: Serialize + DeserializeOwned + PartialEq + fmt::Debug,
    {
        assert!(
            expected_frame.len() >= FRAME_HEADER_LEN,
            "golden frame fixture must contain 4-byte length header"
        );
        let declared_len =
            u32::from_le_bytes(expected_frame[..FRAME_HEADER_LEN].try_into().unwrap()) as usize;
        assert_eq!(
            declared_len,
            expected_frame.len() - FRAME_HEADER_LEN,
            "golden frame header length must match payload byte count"
        );

        let encoded = encode_frame(value).expect("encoding golden fixture must succeed");
        assert_eq!(
            encoded.as_slice(),
            expected_frame,
            "wire bytes drifted from golden fixture for {value:?}"
        );

        let decoded: T =
            decode_frame(expected_frame).expect("decoding golden fixture must succeed");
        assert_eq!(&decoded, value);
    }

    #[test]
    fn v2_constants_and_version_negotiation_contract() {
        assert_eq!(PROTOCOL_VERSION_V1, 1);
        assert_eq!(PROTOCOL_VERSION_V2, 2);
        assert_eq!(PROTOCOL_VERSION, 2);
        assert_eq!(MIN_SUPPORTED_PROTOCOL_VERSION, 2);
        assert_eq!(MAX_SUPPORTED_PROTOCOL_VERSION, 2);
        assert_eq!(MAX_FRAME_LEN, 65_536);
        assert_eq!(MAX_FRAME_SIZE, MAX_FRAME_LEN);
        assert_eq!(FRAME_HEADER_LEN, 4);
        assert_eq!(MAX_WIRE_FRAME_SIZE, 65_540);
        assert_eq!(WINDOWS_SERVICE_NAME, "verve-service");
        assert!(WINDOWS_LEGACY_SERVICE_NAMES.contains(&"io.verve.verve-service"));
        assert!(WINDOWS_LEGACY_SERVICE_NAMES.contains(&"VerveService"));

        assert!(!is_supported_protocol_version(0));
        assert!(!is_supported_protocol_version(PROTOCOL_VERSION_V1));
        assert!(is_supported_protocol_version(PROTOCOL_VERSION_V2));
        assert!(!is_supported_protocol_version(3));
        assert!(!is_supported_protocol_version(u16::MAX));

        assert_eq!(negotiate_version(PROTOCOL_VERSION_V2).unwrap(), 2);
        assert!(check_protocol_version(PROTOCOL_VERSION_V2).is_ok());

        for bad_ver in [0u16, PROTOCOL_VERSION_V1, 3, u16::MAX] {
            let err = negotiate_version(bad_ver)
                .expect_err("unsupported protocol version must be rejected");
            assert_eq!(err.error_code(), ProtocolErrorCode::UnsupportedVersion);
            assert!(matches!(
                err,
                ProtocolError::VersionMismatch {
                    client,
                    server: PROTOCOL_VERSION_V2
                } if client == bad_ver
            ));
            assert!(check_protocol_version(bad_ver).is_err());
        }
    }

    #[test]
    fn handshake_and_error_remain_wire_interoperable_with_v1() {
        // v1 Handshake frame (client_proto_ver = 1) must still decode cleanly in v2 so the server
        // can reply with UnsupportedVersion rather than a codec error.
        assert_golden_frame(
            &IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V1,
            },
            &[0x02, 0x00, 0x00, 0x00, 0x00, 0x01],
        );

        // v2 Handshake frame (client_proto_ver = 2).
        assert_golden_frame(
            &IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V2,
            },
            &[0x02, 0x00, 0x00, 0x00, 0x00, 0x02],
        );

        // Error frame keeps discriminant 5 and identical wire layout to v1.
        assert_golden_frame(
            &IpcResponse::Error {
                code: ProtocolErrorCode::UnsupportedVersion,
                message: "v1".into(),
            },
            &[0x05, 0x00, 0x00, 0x00, 0x05, 0x00, 0x02, b'v', b'1'],
        );
    }

    #[test]
    fn round_trip_all_v2_requests_and_responses() {
        let requests = [
            IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V2,
            },
            IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: r"C:\Program Files\Verve\mihomo.exe".into(),
                config_path: r"C:\Users\demo\active.yaml".into(),
                work_dir: r"C:\Users\demo\runtime".into(),
                ctrl_endpoint: r"\\.\pipe\verve-mihomo-default".into(),
            },
            IpcRequest::StopKernel,
            IpcRequest::RestartKernel { config_path: None },
            IpcRequest::RestartKernel {
                config_path: Some("next.yaml".into()),
            },
            IpcRequest::QueryStatus,
            IpcRequest::ReadStderrTail { max_lines: 128 },
            IpcRequest::StageRuntime {
                config_path: PathBuf::from(r"C:\Users\demo\active.yaml"),
                work_dir: PathBuf::from(r"C:\Users\demo\runtime"),
            },
        ];

        for req in &requests {
            let encoded = encode_frame(req).expect("encode request");
            let decoded: IpcRequest = decode_frame(&encoded).expect("decode request");
            assert_eq!(&decoded, req);
        }

        let responses = [
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION_V2,
                capabilities: ServiceCapabilities::v2_all(),
                running_pid: Some(4242),
                service_version: "0.1.0".into(),
                feature_flags: default_v2_feature_flags(),
                policy: ServicePolicySummary {
                    trusted_dirs: vec![r"C:\Program Files\Verve".into()],
                    pinned_sha256_count: 0,
                    runtime_dir: Some(r"C:\ProgramData\Verve\service-runtime".into()),
                },
            },
            IpcResponse::KernelStarted {
                pid: 4242,
                ctrl_endpoint: r"\\.\pipe\verve-mihomo-default".into(),
            },
            IpcResponse::Stopped,
            IpcResponse::Status(KernelServiceStatus {
                running: true,
                pid: Some(4242),
                kernel_id: Some("mihomo".into()),
                ctrl_endpoint: Some(r"\\.\pipe\verve-mihomo-default".into()),
                last_exit_reason: Some("previous crash: bind failed".into()),
                restart_count: 2,
                staged_config_path: Some(
                    r"C:\ProgramData\Verve\service-runtime\active.yaml".into(),
                ),
            }),
            IpcResponse::StderrTail {
                lines: vec!["line1".into(), "line2".into()],
            },
            IpcResponse::Error {
                code: ProtocolErrorCode::UntrustedBinary,
                message: "outside trusted dir".into(),
            },
            IpcResponse::RuntimeStaged {
                config_path: PathBuf::from(r"C:\ProgramData\Verve\service-runtime\active.yaml"),
                work_dir: PathBuf::from(r"C:\ProgramData\Verve\service-runtime"),
            },
        ];

        for resp in &responses {
            let encoded = encode_frame(resp).expect("encode response");
            let decoded: IpcResponse = decode_frame(&encoded).expect("decode response");
            assert_eq!(&decoded, resp);
        }
    }

    #[test]
    fn golden_wire_bytes_all_protocol_error_codes() {
        let expected: [(ProtocolErrorCode, u8, &str); 8] = [
            (
                ProtocolErrorCode::UnsupportedVersion,
                0x00,
                "unsupported_version",
            ),
            (ProtocolErrorCode::Unauthorized, 0x01, "unauthorized"),
            (ProtocolErrorCode::InvalidArgument, 0x02, "invalid_argument"),
            (ProtocolErrorCode::UntrustedBinary, 0x03, "untrusted_binary"),
            (ProtocolErrorCode::AlreadyRunning, 0x04, "already_running"),
            (ProtocolErrorCode::NotRunning, 0x05, "not_running"),
            (ProtocolErrorCode::SpawnFailed, 0x06, "spawn_failed"),
            (ProtocolErrorCode::Internal, 0x07, "internal"),
        ];

        assert_eq!(ProtocolErrorCode::ALL_V1.len(), expected.len());

        for (idx, (code, disc, name)) in expected.into_iter().enumerate() {
            assert_eq!(ProtocolErrorCode::ALL_V1[idx], code);
            assert_eq!(code.wire_discriminant(), disc);
            assert_eq!(code.as_str(), name);
            assert_eq!(code.to_string(), name);

            assert_golden_frame(&code, &[0x01, 0x00, 0x00, 0x00, disc]);
            assert_golden_frame(
                &IpcResponse::Error {
                    code,
                    message: "fail".into(),
                },
                &[
                    0x07, 0x00, 0x00, 0x00, 0x05, disc, 0x04, b'f', b'a', b'i', b'l',
                ],
            );
        }
    }

    #[test]
    fn decode_rejects_truncated_buffers_and_trailing_bytes() {
        for partial in [&[][..], &[1], &[1, 2], &[1, 2, 3]] {
            assert!(matches!(
                decode_frame::<IpcRequest>(partial),
                Err(ProtocolError::TruncatedFrame {
                    expected: FRAME_HEADER_LEN,
                    actual,
                }) if actual == partial.len()
            ));
        }

        let truncated_payload = [0x0A, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03];
        assert!(matches!(
            decode_frame::<IpcRequest>(&truncated_payload),
            Err(ProtocolError::TruncatedFrame {
                expected: 14,
                actual: 7,
            })
        ));

        let mut frame = encode_frame(&IpcRequest::QueryStatus).unwrap();
        let truncated = &frame[..frame.len() - 1];
        assert!(matches!(
            decode_frame::<IpcRequest>(truncated),
            Err(ProtocolError::TruncatedFrame {
                expected: 5,
                actual: 4,
            })
        ));

        frame.push(0xAA);
        assert!(matches!(
            decode_frame::<IpcRequest>(&frame),
            Err(ProtocolError::TrailingBytes { trailing: 1 })
        ));

        let smuggled = [0x03, 0x00, 0x00, 0x00, 0x04, 0xDE, 0xAD];
        assert!(matches!(
            decode_frame::<IpcRequest>(&smuggled),
            Err(ProtocolError::TrailingBytes { trailing: 2 })
        ));
    }

    #[test]
    fn codec_enforces_exact_max_frame_size_boundary() {
        let max_msg_len = MAX_FRAME_LEN - 5;
        let exact_max = IpcResponse::Error {
            code: ProtocolErrorCode::Internal,
            message: "x".repeat(max_msg_len),
        };
        let encoded = encode_frame(&exact_max).expect("exact MAX_FRAME_LEN payload must encode");
        assert_eq!(encoded.len(), MAX_WIRE_FRAME_SIZE);
        let decoded: IpcResponse =
            decode_frame(&encoded).expect("exact MAX_FRAME_LEN payload must decode");
        assert_eq!(decoded, exact_max);

        let one_over = IpcResponse::Error {
            code: ProtocolErrorCode::Internal,
            message: "x".repeat(max_msg_len + 1),
        };
        assert!(matches!(
            encode_frame(&one_over),
            Err(ProtocolError::FrameTooLarge {
                len,
                max: MAX_FRAME_LEN,
            }) if len == MAX_FRAME_LEN + 1
        ));

        for bad_len in [u32::try_from(MAX_FRAME_LEN + 1).unwrap(), u32::MAX] {
            let hdr = bad_len.to_le_bytes();
            assert!(matches!(
                decode_frame_header(hdr),
                Err(ProtocolError::FrameTooLarge {
                    len,
                    max: MAX_FRAME_LEN,
                }) if len == bad_len as usize
            ));

            let mut bad_frame = Vec::from(hdr);
            bad_frame.extend_from_slice(&[0u8; 8]);
            assert!(matches!(
                decode_frame::<IpcRequest>(&bad_frame),
                Err(ProtocolError::FrameTooLarge {
                    len,
                    max: MAX_FRAME_LEN,
                }) if len == bad_len as usize
            ));
        }
    }

    #[test]
    fn decode_rejects_corrupt_payloads() {
        let empty_payload = [0x00, 0x00, 0x00, 0x00];
        assert!(matches!(
            decode_frame::<IpcRequest>(&empty_payload),
            Err(ProtocolError::Codec(_))
        ));

        // Unknown IpcRequest discriminant (7)
        let unknown_req_disc = [0x01, 0x00, 0x00, 0x00, 0x07];
        assert!(matches!(
            decode_frame::<IpcRequest>(&unknown_req_disc),
            Err(ProtocolError::Codec(_))
        ));

        // Unknown IpcResponse discriminant (7)
        let unknown_resp_disc = [0x01, 0x00, 0x00, 0x00, 0x07];
        assert!(matches!(
            decode_frame::<IpcResponse>(&unknown_resp_disc),
            Err(ProtocolError::Codec(_))
        ));

        let unknown_err_code = [0x03, 0x00, 0x00, 0x00, 0x05, 0x08, 0x00];
        assert!(matches!(
            decode_frame::<IpcResponse>(&unknown_err_code),
            Err(ProtocolError::Codec(_))
        ));

        let invalid_utf8 = [0x05, 0x00, 0x00, 0x00, 0x03, 0x01, 0x02, 0xFF, 0xFE];
        assert!(matches!(
            decode_frame::<IpcRequest>(&invalid_utf8),
            Err(ProtocolError::Codec(_))
        ));

        let invalid_bool = [0x05, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00];
        assert!(matches!(
            decode_frame::<ServiceCapabilities>(&invalid_bool),
            Err(ProtocolError::Codec(_))
        ));

        let truncated_varint = [0x02, 0x00, 0x00, 0x00, 0x05, 0x80];
        assert!(matches!(
            decode_frame::<IpcRequest>(&truncated_varint),
            Err(ProtocolError::Codec(_))
        ));
    }
}
