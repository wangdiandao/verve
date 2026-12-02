//! Frozen v1 local IPC protocol contract shared between `verve-app` (`verve-core`) and
//! `verve-service`.
//!
//! # Wire Framing (`v1`)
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
//! # Frozen v1 Discriminants & Compatibility Rules
//!
//! `postcard` serializes enums by zero-based variant declaration order (varint) and structs in
//! field declaration order. Within protocol version [`PROTOCOL_VERSION_V1`] (`1`):
//!
//! - Existing enum variant indices and field orders are **frozen** and verified by golden wire
//!   byte fixtures in unit tests.
//! - Variants and fields must never be reordered, removed, or have their types changed in v1.
//! - Incompatible wire changes require incrementing the protocol version and negotiating support
//!   through [`IpcRequest::Handshake`] / [`negotiate_version`].
//!
//! ## `IpcRequest` Discriminants (v1)
//!
//! | Index | Variant | Payload |
//! | :---: | :--- | :--- |
//! | `0` | [`IpcRequest::Handshake`] | `{ client_proto_ver: u16 }` |
//! | `1` | [`IpcRequest::StartKernel`] | `{ kernel_id, bin_path, config_path, work_dir, ctrl_endpoint }` |
//! | `2` | [`IpcRequest::StopKernel`] | *(unit)* |
//! | `3` | [`IpcRequest::RestartKernel`] | `{ config_path: Option<String> }` |
//! | `4` | [`IpcRequest::QueryStatus`] | *(unit)* |
//! | `5` | [`IpcRequest::ReadStderrTail`] | `{ max_lines: u16 }` |
//!
//! ## `IpcResponse` Discriminants (v1)
//!
//! | Index | Variant | Payload |
//! | :---: | :--- | :--- |
//! | `0` | [`IpcResponse::HandshakeAck`] | `{ server_proto_ver: u16, capabilities: ServiceCapabilities, running_pid: Option<u32> }` |
//! | `1` | [`IpcResponse::KernelStarted`] | `{ pid: u32, ctrl_endpoint: String }` |
//! | `2` | [`IpcResponse::Stopped`] | *(unit)* |
//! | `3` | [`IpcResponse::Status`] | `KernelServiceStatus` |
//! | `4` | [`IpcResponse::StderrTail`] | `{ lines: Vec<String> }` |
//! | `5` | [`IpcResponse::Error`] | `{ code: ProtocolErrorCode, message: String }` |
//!
//! ## `ProtocolErrorCode` Discriminants (v1)
//!
//! | Index | Variant | Meaning |
//! | :---: | :--- | :--- |
//! | `0` | [`ProtocolErrorCode::UnsupportedVersion`] | Client/server protocol versions are incompatible |
//! | `1` | [`ProtocolErrorCode::Unauthorized`] | OS peer credential / ACL check failed |
//! | `2` | [`ProtocolErrorCode::InvalidArgument`] | Malformed frame or invalid request argument |
//! | `3` | [`ProtocolErrorCode::UntrustedBinary`] | Binary outside trusted dirs or SHA-256 mismatch |
//! | `4` | [`ProtocolErrorCode::AlreadyRunning`] | Supervised kernel process already active |
//! | `5` | [`ProtocolErrorCode::NotRunning`] | No supervised kernel process is active |
//! | `6` | [`ProtocolErrorCode::SpawnFailed`] | OS spawn/supervision failure |
//! | `7` | [`ProtocolErrorCode::Internal`] | Unexpected internal daemon failure |

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Frozen v1 wire protocol version number.
pub const PROTOCOL_VERSION_V1: u16 = 1;

/// Lowest wire protocol version accepted by this crate during [`negotiate_version`].
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V1;

/// Highest wire protocol version accepted by this crate during [`negotiate_version`].
pub const MAX_SUPPORTED_PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V1;

/// Current wire protocol version spoken by `verve-app` and `verve-service`.
///
/// Alias of [`PROTOCOL_VERSION_V1`] retained for stable downstream compatibility.
pub const PROTOCOL_VERSION: u16 = PROTOCOL_VERSION_V1;

/// Maximum permitted payload length (in bytes) for a single IPC frame (`64 KiB`).
pub const MAX_FRAME_LEN: usize = 64 * 1024;

/// Maximum permitted payload size (in bytes) for a single IPC frame.
///
/// Alias of [`MAX_FRAME_LEN`].
pub const MAX_FRAME_SIZE: usize = MAX_FRAME_LEN;

/// Length in bytes of the fixed little-endian `u32` frame length header (`4` bytes).
pub const FRAME_HEADER_LEN: usize = std::mem::size_of::<u32>();

/// Maximum total byte length of a single complete wire frame (`FRAME_HEADER_LEN + MAX_FRAME_SIZE`).
pub const MAX_WIRE_FRAME_SIZE: usize = FRAME_HEADER_LEN + MAX_FRAME_SIZE;

/// Default `verve-service` Named Pipe endpoint on Windows.
pub const WINDOWS_DEFAULT_SERVICE_ENDPOINT: &str = r"\\.\pipe\verve-service";

/// Default `verve-service` Unix Domain Socket endpoint on macOS (`/var/run` since `/` is SIP read-only).
pub const MACOS_DEFAULT_SERVICE_ENDPOINT: &str = "/var/run/verve/verve-service.sock";

/// Default `verve-service` Unix Domain Socket endpoint on Linux and other Unix systems.
pub const LINUX_DEFAULT_SERVICE_ENDPOINT: &str = "/run/verve/verve-service.sock";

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
/// Variant declaration order is part of the frozen v1 wire contract (`0..=5`).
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
        /// Working directory passed to the kernel process.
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
}

/// Responses sent by `verve-service` back to `verve-app`.
///
/// Variant declaration order is part of the frozen v1 wire contract (`0..=5`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcResponse {
    /// Discriminant `0`: Confirms protocol compatibility and advertises daemon capabilities.
    HandshakeAck {
        /// Negotiated protocol version spoken by the daemon.
        server_proto_ver: u16,
        /// Capabilities advertised by this service build.
        capabilities: ServiceCapabilities,
        /// PID of an already-running supervised kernel process, if present.
        running_pid: Option<u32>,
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
}

/// Capabilities advertised by `verve-service` during [`IpcRequest::Handshake`].
///
/// Field declaration order is part of the frozen v1 wire contract:
/// `(supports_tun, supports_restart, supports_stderr_tail)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceCapabilities {
    /// Whether the service can supervise kernels configured for TUN mode.
    pub supports_tun: bool,
    /// Whether the service supports in-place kernel restart commands.
    pub supports_restart: bool,
    /// Whether the service retains a bounded kernel stderr ring buffer.
    pub supports_stderr_tail: bool,
}

impl ServiceCapabilities {
    /// Returns the full set of capabilities supported by the v1 `verve-service` contract.
    pub const fn v1_all() -> Self {
        Self {
            supports_tun: true,
            supports_restart: true,
            supports_stderr_tail: true,
        }
    }
}

/// Current status of the kernel process supervised by `verve-service`.
///
/// Field declaration order is part of the frozen v1 wire contract:
/// `(running, pid, kernel_id, ctrl_endpoint)`.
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
}

/// Stable error codes returned in [`IpcResponse::Error`].
///
/// Variant declaration order is part of the frozen v1 wire contract (`0..=7`).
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
    /// All frozen v1 [`ProtocolErrorCode`] variants ordered by their wire discriminant (`0..=7`).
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

    /// Returns the frozen v1 wire discriminant index for this error code (`0..=7`).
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
            "wire bytes drifted from frozen v1 golden fixture for {value:?}"
        );

        let decoded: T =
            decode_frame(expected_frame).expect("decoding golden fixture must succeed");
        assert_eq!(&decoded, value);
    }

    #[test]
    fn v1_constants_and_version_negotiation_contract() {
        assert_eq!(PROTOCOL_VERSION_V1, 1);
        assert_eq!(PROTOCOL_VERSION, 1);
        assert_eq!(MIN_SUPPORTED_PROTOCOL_VERSION, 1);
        assert_eq!(MAX_SUPPORTED_PROTOCOL_VERSION, 1);
        assert_eq!(MAX_FRAME_LEN, 65_536);
        assert_eq!(MAX_FRAME_SIZE, MAX_FRAME_LEN);
        assert_eq!(FRAME_HEADER_LEN, 4);
        assert_eq!(MAX_WIRE_FRAME_SIZE, 65_540);

        assert!(!is_supported_protocol_version(0));
        assert!(is_supported_protocol_version(PROTOCOL_VERSION_V1));
        assert!(!is_supported_protocol_version(2));
        assert!(!is_supported_protocol_version(u16::MAX));

        assert_eq!(negotiate_version(PROTOCOL_VERSION_V1).unwrap(), 1);
        assert!(check_protocol_version(PROTOCOL_VERSION_V1).is_ok());

        for bad_ver in [0u16, 2, 3, u16::MAX] {
            let err = negotiate_version(bad_ver)
                .expect_err("unsupported protocol version must be rejected");
            assert_eq!(err.error_code(), ProtocolErrorCode::UnsupportedVersion);
            assert!(matches!(
                err,
                ProtocolError::VersionMismatch {
                    client,
                    server: PROTOCOL_VERSION_V1
                } if client == bad_ver
            ));
            assert!(check_protocol_version(bad_ver).is_err());
        }
    }

    #[test]
    fn golden_wire_bytes_all_six_ipc_request_primitives() {
        // 0: Handshake { client_proto_ver: 1 }
        assert_golden_frame(
            &IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V1,
            },
            &[
                0x02, 0x00, 0x00, 0x00, // payload len = 2
                0x00, // discriminant 0 (Handshake)
                0x01, // client_proto_ver = 1
            ],
        );

        // 1: StartKernel { kernel_id, bin_path, config_path, work_dir, ctrl_endpoint }
        assert_golden_frame(
            &IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: "C:\\bin\\m.exe".into(),
                config_path: "C:\\cfg\\a.yaml".into(),
                work_dir: "C:\\work".into(),
                ctrl_endpoint: r"\\.\pipe\v".into(),
            },
            &[
                0x36, 0x00, 0x00, 0x00, // payload len = 54
                0x01, // discriminant 1 (StartKernel)
                0x06, b'm', b'i', b'h', b'o', b'm', b'o', // kernel_id
                0x0C, b'C', b':', b'\\', b'b', b'i', b'n', b'\\', b'm', b'.', b'e', b'x',
                b'e', // bin_path
                0x0D, b'C', b':', b'\\', b'c', b'f', b'g', b'\\', b'a', b'.', b'y', b'a', b'm',
                b'l', // config_path
                0x07, b'C', b':', b'\\', b'w', b'o', b'r', b'k', // work_dir
                0x0A, b'\\', b'\\', b'.', b'\\', b'p', b'i', b'p', b'e', b'\\',
                b'v', // ctrl_endpoint
            ],
        );

        // 2: StopKernel
        assert_golden_frame(
            &IpcRequest::StopKernel,
            &[
                0x01, 0x00, 0x00, 0x00, // payload len = 1
                0x02, // discriminant 2 (StopKernel)
            ],
        );

        // 3a: RestartKernel { config_path: None }
        assert_golden_frame(
            &IpcRequest::RestartKernel { config_path: None },
            &[
                0x02, 0x00, 0x00, 0x00, // payload len = 2
                0x03, // discriminant 3 (RestartKernel)
                0x00, // None
            ],
        );

        // 3b: RestartKernel { config_path: Some("next.yaml") }
        assert_golden_frame(
            &IpcRequest::RestartKernel {
                config_path: Some("next.yaml".into()),
            },
            &[
                0x0C, 0x00, 0x00, 0x00, // payload len = 12
                0x03, // discriminant 3 (RestartKernel)
                0x01, // Some
                0x09, b'n', b'e', b'x', b't', b'.', b'y', b'a', b'm', b'l',
            ],
        );

        // 4: QueryStatus
        assert_golden_frame(
            &IpcRequest::QueryStatus,
            &[
                0x01, 0x00, 0x00, 0x00, // payload len = 1
                0x04, // discriminant 4 (QueryStatus)
            ],
        );

        // 5a: ReadStderrTail { max_lines: 0 }
        assert_golden_frame(
            &IpcRequest::ReadStderrTail { max_lines: 0 },
            &[
                0x02, 0x00, 0x00, 0x00, // payload len = 2
                0x05, // discriminant 5 (ReadStderrTail)
                0x00, // max_lines = 0
            ],
        );

        // 5b: ReadStderrTail { max_lines: 128 } (2-byte varint boundary)
        assert_golden_frame(
            &IpcRequest::ReadStderrTail { max_lines: 128 },
            &[
                0x03, 0x00, 0x00, 0x00, // payload len = 3
                0x05, // discriminant 5 (ReadStderrTail)
                0x80, 0x01, // max_lines = 128
            ],
        );

        // 5c: ReadStderrTail { max_lines: u16::MAX } (3-byte varint boundary)
        assert_golden_frame(
            &IpcRequest::ReadStderrTail {
                max_lines: u16::MAX,
            },
            &[
                0x04, 0x00, 0x00, 0x00, // payload len = 4
                0x05, // discriminant 5 (ReadStderrTail)
                0xFF, 0xFF, 0x03, // max_lines = 65535
            ],
        );
    }

    #[test]
    fn golden_wire_bytes_all_ipc_responses_capabilities_and_status() {
        // ServiceCapabilities standalone field ordering lock
        assert_golden_frame(
            &ServiceCapabilities::default(),
            &[0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        );
        assert_golden_frame(
            &ServiceCapabilities {
                supports_tun: true,
                supports_restart: false,
                supports_stderr_tail: false,
            },
            &[0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00],
        );
        assert_golden_frame(
            &ServiceCapabilities {
                supports_tun: false,
                supports_restart: true,
                supports_stderr_tail: false,
            },
            &[0x03, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00],
        );
        assert_golden_frame(
            &ServiceCapabilities {
                supports_tun: false,
                supports_restart: false,
                supports_stderr_tail: true,
            },
            &[0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01],
        );
        assert_golden_frame(
            &ServiceCapabilities::v1_all(),
            &[0x03, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01],
        );

        // 0a: HandshakeAck (no running kernel)
        assert_golden_frame(
            &IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION_V1,
                capabilities: ServiceCapabilities::v1_all(),
                running_pid: None,
            },
            &[
                0x06, 0x00, 0x00, 0x00, // payload len = 6
                0x00, // discriminant 0 (HandshakeAck)
                0x01, // server_proto_ver = 1
                0x01, 0x01, 0x01, // capabilities (tun, restart, stderr_tail)
                0x00, // running_pid = None
            ],
        );

        // 0b: HandshakeAck (running_pid = Some(4242))
        assert_golden_frame(
            &IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION_V1,
                capabilities: ServiceCapabilities {
                    supports_tun: true,
                    supports_restart: false,
                    supports_stderr_tail: true,
                },
                running_pid: Some(4242),
            },
            &[
                0x08, 0x00, 0x00, 0x00, // payload len = 8
                0x00, // discriminant 0 (HandshakeAck)
                0x01, // server_proto_ver = 1
                0x01, 0x00, 0x01, // capabilities
                0x01, 0x92, 0x21, // running_pid = Some(4242)
            ],
        );

        // 1: KernelStarted
        assert_golden_frame(
            &IpcResponse::KernelStarted {
                pid: 4242,
                ctrl_endpoint: r"\\.\pipe\verve".into(),
            },
            &[
                0x12, 0x00, 0x00, 0x00, // payload len = 18
                0x01, // discriminant 1 (KernelStarted)
                0x92, 0x21, // pid = 4242
                0x0E, b'\\', b'\\', b'.', b'\\', b'p', b'i', b'p', b'e', b'\\', b'v', b'e', b'r',
                b'v', b'e',
            ],
        );

        // 2: Stopped
        assert_golden_frame(
            &IpcResponse::Stopped,
            &[
                0x01, 0x00, 0x00, 0x00, // payload len = 1
                0x02, // discriminant 2 (Stopped)
            ],
        );

        // 3a: Status (stopped / default)
        assert_golden_frame(
            &IpcResponse::Status(KernelServiceStatus::default()),
            &[
                0x05, 0x00, 0x00, 0x00, // payload len = 5
                0x03, // discriminant 3 (Status)
                0x00, // running = false
                0x00, // pid = None
                0x00, // kernel_id = None
                0x00, // ctrl_endpoint = None
            ],
        );

        // 3b: Status (running)
        assert_golden_frame(
            &IpcResponse::Status(KernelServiceStatus {
                running: true,
                pid: Some(4242),
                kernel_id: Some("mihomo".into()),
                ctrl_endpoint: Some("pipe://ctrl".into()),
            }),
            &[
                0x1A, 0x00, 0x00, 0x00, // payload len = 26
                0x03, // discriminant 3 (Status)
                0x01, // running = true
                0x01, 0x92, 0x21, // pid = Some(4242)
                0x01, 0x06, b'm', b'i', b'h', b'o', b'm', b'o', // kernel_id = Some("mihomo")
                0x01, 0x0B, b'p', b'i', b'p', b'e', b':', b'/', b'/', b'c', b't', b'r',
                b'l', // ctrl_endpoint = Some("pipe://ctrl")
            ],
        );

        // 4a: StderrTail (empty)
        assert_golden_frame(
            &IpcResponse::StderrTail { lines: Vec::new() },
            &[
                0x02, 0x00, 0x00, 0x00, // payload len = 2
                0x04, // discriminant 4 (StderrTail)
                0x00, // 0 lines
            ],
        );

        // 4b: StderrTail (populated)
        assert_golden_frame(
            &IpcResponse::StderrTail {
                lines: vec!["ok".into(), "err".into()],
            },
            &[
                0x09, 0x00, 0x00, 0x00, // payload len = 9
                0x04, // discriminant 4 (StderrTail)
                0x02, // 2 lines
                0x02, b'o', b'k', // "ok"
                0x03, b'e', b'r', b'r', // "err"
            ],
        );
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

            // Standalone ProtocolErrorCode golden wire frame
            assert_golden_frame(&code, &[0x01, 0x00, 0x00, 0x00, disc]);

            // Embedded inside IpcResponse::Error golden wire frame
            assert_golden_frame(
                &IpcResponse::Error {
                    code,
                    message: "fail".into(),
                },
                &[
                    0x07, 0x00, 0x00, 0x00, // payload len = 7
                    0x05, // discriminant 5 (IpcResponse::Error)
                    disc, // ProtocolErrorCode discriminant
                    0x04, b'f', b'a', b'i', b'l', // message = "fail"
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

        // Declared payload length 10, only 3 payload bytes provided.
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

        // Smuggled trailing bytes inside the declared payload length must also be rejected.
        let smuggled = [
            0x03, 0x00, 0x00, 0x00, // payload len = 3
            0x04, // valid QueryStatus (1 byte)
            0xDE, 0xAD, // 2 unconsumed trailing bytes inside payload
        ];
        assert!(matches!(
            decode_frame::<IpcRequest>(&smuggled),
            Err(ProtocolError::TrailingBytes { trailing: 2 })
        ));
    }

    #[test]
    fn codec_enforces_exact_max_frame_size_boundary() {
        // IpcResponse::Error overhead for message of length L >= 16384:
        // 1 (discriminant 5) + 1 (code 7) + 3 (varint len for 65531) = 5 bytes.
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

        // 1 byte over MAX_FRAME_LEN must fail on encode.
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

        // Oversized header values on decode / decode_frame_header.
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
        // Empty 0-byte payload
        let empty_payload = [0x00, 0x00, 0x00, 0x00];
        assert!(matches!(
            decode_frame::<IpcRequest>(&empty_payload),
            Err(ProtocolError::Codec(_))
        ));

        // Unknown IpcRequest enum discriminant (6)
        let unknown_req_disc = [0x01, 0x00, 0x00, 0x00, 0x06];
        assert!(matches!(
            decode_frame::<IpcRequest>(&unknown_req_disc),
            Err(ProtocolError::Codec(_))
        ));

        // Unknown IpcResponse enum discriminant (6)
        let unknown_resp_disc = [0x01, 0x00, 0x00, 0x00, 0x06];
        assert!(matches!(
            decode_frame::<IpcResponse>(&unknown_resp_disc),
            Err(ProtocolError::Codec(_))
        ));

        // Unknown ProtocolErrorCode discriminant (8) inside IpcResponse::Error
        let unknown_err_code = [0x03, 0x00, 0x00, 0x00, 0x05, 0x08, 0x00];
        assert!(matches!(
            decode_frame::<IpcResponse>(&unknown_err_code),
            Err(ProtocolError::Codec(_))
        ));

        // Invalid UTF-8 bytes in string field (RestartKernel::Some with 0xFF 0xFE)
        let invalid_utf8 = [0x05, 0x00, 0x00, 0x00, 0x03, 0x01, 0x02, 0xFF, 0xFE];
        assert!(matches!(
            decode_frame::<IpcRequest>(&invalid_utf8),
            Err(ProtocolError::Codec(_))
        ));

        // Invalid bool value (0x02) in ServiceCapabilities
        let invalid_bool = [0x03, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00];
        assert!(matches!(
            decode_frame::<ServiceCapabilities>(&invalid_bool),
            Err(ProtocolError::Codec(_))
        ));

        // Truncated varint (continuation bit set on final byte)
        let truncated_varint = [0x02, 0x00, 0x00, 0x00, 0x05, 0x80];
        assert!(matches!(
            decode_frame::<IpcRequest>(&truncated_varint),
            Err(ProtocolError::Codec(_))
        ));
    }
}
