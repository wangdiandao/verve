//! Length-prefixed `verve-protocol` IPC client and elevated service control backend.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use verve_kernel::{
    KernelError, RemoteKernelStatus, RemoteServiceInfo, ServiceIpcClient, StagedRuntimePaths,
};
use verve_protocol::{
    FRAME_HEADER_LEN, IpcRequest, IpcResponse, PROTOCOL_VERSION, ProtocolError, ProtocolErrorCode,
    ServiceCapabilities, ServicePolicySummary, decode_frame_header, decode_frame_payload,
    encode_frame,
};
use verve_sys::{ElevatedRunOptions, OsPrivilegeElevator, PrivilegeElevator};

use crate::error::CoreError;

/// Default timeout for establishing a local Named Pipe / Unix Domain Socket connection to `verve-service`.
pub const DEFAULT_IPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout for writing a single IPC request frame to `verve-service`.
pub const DEFAULT_IPC_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Default read timeout for fast queries (`Handshake`, `QueryStatus`, `ReadStderrTail`).
pub const DEFAULT_IPC_FAST_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Default read timeout for lifecycle mutations (`StartKernel`, `StopKernel`, `RestartKernel`, `StageRuntime`).
pub const DEFAULT_IPC_MUTATION_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Number of `ERROR_PIPE_BUSY` retry attempts on Windows (`40 x 50ms = ~2s` retry window).
#[cfg(windows)]
const WINDOWS_PIPE_BUSY_MAX_ATTEMPTS: u32 = 40;

/// Delay between `ERROR_PIPE_BUSY` retry attempts on Windows.
#[cfg(windows)]
const WINDOWS_PIPE_BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Returns the canonical platform-native default IPC endpoint for `verve-service`.
pub fn default_service_ipc_endpoint() -> &'static str {
    #[cfg(windows)]
    {
        verve_protocol::WINDOWS_DEFAULT_SERVICE_ENDPOINT
    }
    #[cfg(target_os = "macos")]
    {
        verve_protocol::MACOS_DEFAULT_SERVICE_ENDPOINT
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        verve_protocol::LINUX_DEFAULT_SERVICE_ENDPOINT
    }
}

/// Structured machine-readable classification of `verve-service` IPC / protocol errors.
///
/// Exposed in [`crate::RuntimeSlice::service_error_kind`] so desktop UI layers can distinguish
/// transient unavailability from actionable repair/reinstall conditions (such as protocol version
/// mismatch or untrusted Mihomo binary policy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceErrorKind {
    /// Client and service protocol versions are incompatible (requires service reinstall/upgrade).
    UnsupportedVersion,
    /// OS-level peer authentication failed (requires service repair/reinstall).
    Unauthorized,
    /// Request arguments or staged runtime assets failed service validation.
    InvalidArgument,
    /// Mihomo binary path/hash failed service allowlist policy (requires service reinstall).
    UntrustedBinary,
    /// A supervised kernel process is already active.
    AlreadyRunning,
    /// No supervised kernel process is currently running.
    NotRunning,
    /// Service failed to spawn or stabilize the Mihomo kernel process.
    SpawnFailed,
    /// Unexpected internal error inside `verve-service`.
    Internal,
    /// IPC connect, write, or response read timed out.
    Timeout,
    /// Service daemon is not installed, stopped, or unreachable on its IPC endpoint.
    Unreachable,
}

impl ServiceErrorKind {
    /// Maps a wire [`ProtocolErrorCode`] to a [`ServiceErrorKind`].
    pub const fn from_protocol_code(code: ProtocolErrorCode) -> Self {
        match code {
            ProtocolErrorCode::UnsupportedVersion => Self::UnsupportedVersion,
            ProtocolErrorCode::Unauthorized => Self::Unauthorized,
            ProtocolErrorCode::InvalidArgument => Self::InvalidArgument,
            ProtocolErrorCode::UntrustedBinary => Self::UntrustedBinary,
            ProtocolErrorCode::AlreadyRunning => Self::AlreadyRunning,
            ProtocolErrorCode::NotRunning => Self::NotRunning,
            ProtocolErrorCode::SpawnFailed => Self::SpawnFailed,
            ProtocolErrorCode::Internal => Self::Internal,
        }
    }

    /// Returns `true` when this error strongly indicates the user should run Service Repair / Reinstall.
    pub const fn needs_service_repair(self) -> bool {
        matches!(
            self,
            Self::UnsupportedVersion | Self::UntrustedBinary | Self::Unauthorized
        )
    }

    /// Recovers the structured [`ServiceErrorKind`] from a [`KernelError`] returned by [`ServiceIpcClient`].
    pub fn from_kernel_error(err: &KernelError) -> Self {
        match err {
            KernelError::Timeout => Self::Timeout,
            KernelError::NotRunning => Self::NotRunning,
            KernelError::AlreadyRunning { .. } => Self::AlreadyRunning,
            KernelError::Io(io_err) if io_err.kind() == std::io::ErrorKind::PermissionDenied => {
                Self::Unauthorized
            }
            KernelError::ServiceUnavailable | KernelError::Io(_) => Self::Unreachable,
            KernelError::Protocol(msg) => Self::parse_protocol_message(msg),
            _ => Self::Internal,
        }
    }

    fn parse_protocol_message(msg: &str) -> Self {
        let trimmed = msg.trim();
        for code in ProtocolErrorCode::ALL {
            let debug_prefix = format!("{code:?}:");
            let tag_prefix = format!("[code={}]", code.as_str());
            if trimmed.starts_with(&debug_prefix)
                || trimmed.starts_with(&tag_prefix)
                || trimmed.contains(&tag_prefix)
            {
                return Self::from_protocol_code(code);
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("protocol version mismatch") || lower.contains("unsupported protocol") {
            Self::UnsupportedVersion
        } else if lower.contains("untrusted") || lower.contains("allowlist") {
            Self::UntrustedBinary
        } else if lower.contains("unauthorized") || lower.contains("permission denied") {
            Self::Unauthorized
        } else if lower.contains("already running") {
            Self::AlreadyRunning
        } else if lower.contains("not running") {
            Self::NotRunning
        } else if lower.contains("spawn") {
            Self::SpawnFailed
        } else if lower.contains("timed out") || lower.contains("timeout") {
            Self::Timeout
        } else {
            Self::Internal
        }
    }
}

/// Async abstraction for installing and uninstalling the privileged `verve-service` OS daemon.
pub trait ServiceControlBackend: Send + Sync {
    /// Installs `verve-service` with the supplied trusted binary directories.
    fn install_service<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>>;

    /// Installs `verve-service` with both trusted binary directories and SHA-256 binary pins
    /// (`--allow-sha256`).
    ///
    /// Defaults to calling [`Self::install_service`] for backward compatibility with existing mocks.
    fn install_service_with_options<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
        allowed_sha256_hex: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        let _ = allowed_sha256_hex;
        self.install_service(trusted_dirs)
    }

    /// Uninstalls `verve-service` from the host OS service manager.
    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>>;
}

/// Production [`ServiceControlBackend`] invoking the sibling `verve-service` executable under
/// OS privilege elevation (`ShellExecuteExW("runas")` on Windows, `osascript` on macOS, `pkexec` on Linux).
#[derive(Clone)]
pub struct OsServiceControlBackend {
    elevator: Arc<dyn PrivilegeElevator>,
}

impl std::fmt::Debug for OsServiceControlBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsServiceControlBackend").finish()
    }
}

impl Default for OsServiceControlBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl OsServiceControlBackend {
    /// Creates an [`OsServiceControlBackend`] backed by [`OsPrivilegeElevator`].
    pub fn new() -> Self {
        Self {
            elevator: Arc::new(OsPrivilegeElevator),
        }
    }

    /// Creates an [`OsServiceControlBackend`] with a custom [`PrivilegeElevator`] (useful for tests).
    pub fn with_elevator(elevator: Arc<dyn PrivilegeElevator>) -> Self {
        Self { elevator }
    }

    /// Locates the `verve-service` executable shipped next to the current binary.
    ///
    /// Deliberately never searches `PATH`: the resolved binary is executed elevated, so a
    /// user-writable `PATH` entry must not be able to substitute it.
    pub fn locate_service_binary() -> Result<PathBuf, CoreError> {
        let current = std::env::current_exe().map_err(|err| {
            CoreError::Kernel(KernelError::Protocol(format!(
                "cannot resolve the application executable to locate verve-service: {err}"
            )))
        })?;
        Self::locate_service_binary_in(current.parent().unwrap_or_else(|| Path::new(".")))
    }

    /// Resolves `verve-service` strictly as a regular file inside `app_dir`.
    pub fn locate_service_binary_in(app_dir: &Path) -> Result<PathBuf, CoreError> {
        let bin_name = if cfg!(windows) {
            "verve-service.exe"
        } else {
            "verve-service"
        };
        let sibling = app_dir.join(bin_name);
        if sibling.is_file() {
            return Ok(sibling);
        }
        Err(CoreError::Kernel(KernelError::Protocol(format!(
            "privileged service executable `{bin_name}` was not found next to the application binary in '{}'; reinstall Verve",
            app_dir.display()
        ))))
    }

    async fn run_service_cli_elevated(
        &self,
        mut args: Vec<String>,
        action_tag: &str,
    ) -> Result<(), CoreError> {
        let bin = Self::locate_service_binary()?;
        let unique_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let diag_log = std::env::temp_dir().join(format!(
            "verve-service-{action_tag}-{}-{unique_nanos}.log",
            std::process::id()
        ));
        args.push("--log-file".to_owned());
        args.push(diag_log.to_string_lossy().into_owned());

        let options = ElevatedRunOptions::default().with_diagnostic_log(diag_log.clone());
        let elevator = Arc::clone(&self.elevator);
        let result = tokio::task::spawn_blocking(move || {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let outcome = elevator.run_elevated_with_options(&bin, &arg_refs, &options);
            let _ = std::fs::remove_file(&diag_log);
            outcome
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;

        if result.success() {
            Ok(())
        } else {
            Err(CoreError::Kernel(KernelError::Protocol(format!(
                "elevated verve-service command failed with exit code {}",
                result.exit_code
            ))))
        }
    }
}

impl ServiceControlBackend for OsServiceControlBackend {
    fn install_service<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        self.install_service_with_options(trusted_dirs, &[])
    }

    fn install_service_with_options<'a>(
        &'a self,
        trusted_dirs: &'a [PathBuf],
        allowed_sha256_hex: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let mut args = vec!["--install".to_owned()];
            // Record the unelevated desktop user as the service owner: only this account (plus
            // SYSTEM / root and elevated administrators) may use the service afterwards.
            match verve_sys::current_user_id() {
                Some(owner) => {
                    args.push("--owner".to_owned());
                    args.push(owner);
                }
                None => tracing::warn!(
                    "could not resolve the current user identity; installing verve-service without an owner"
                ),
            }
            for dir in trusted_dirs {
                args.push("--trusted-dir".to_owned());
                args.push(dir.to_string_lossy().into_owned());
            }
            for hash in allowed_sha256_hex {
                let trimmed = hash.trim();
                if !trimmed.is_empty() {
                    args.push("--allow-sha256".to_owned());
                    args.push(trimmed.to_owned());
                }
            }
            self.run_service_cli_elevated(args, "install").await
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            self.run_service_cli_elevated(vec!["--uninstall".to_owned()], "uninstall")
                .await
        })
    }
}

#[derive(Debug, Clone)]
struct HandshakeSummary {
    server_proto_ver: u16,
    capabilities: ServiceCapabilities,
    service_version: String,
    feature_flags: Vec<String>,
    #[allow(dead_code)]
    policy: ServicePolicySummary,
}

/// Local IPC client speaking length-prefixed `verve-protocol` frames to `verve-service`,
/// with strict connect/write/read timeouts so a hung pipe can never deadlock `AppCoordinator`.
#[derive(Debug, Clone)]
pub struct ProtocolServiceIpcClient {
    endpoint: String,
    connect_timeout: Duration,
    write_timeout: Duration,
    fast_read_timeout: Duration,
    mutation_read_timeout: Duration,
}

impl ProtocolServiceIpcClient {
    /// Creates a new IPC client targeting `endpoint` (Named Pipe on Windows, Unix socket on Unix).
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            connect_timeout: DEFAULT_IPC_CONNECT_TIMEOUT,
            write_timeout: DEFAULT_IPC_WRITE_TIMEOUT,
            fast_read_timeout: DEFAULT_IPC_FAST_READ_TIMEOUT,
            mutation_read_timeout: DEFAULT_IPC_MUTATION_READ_TIMEOUT,
        }
    }

    /// Creates a new IPC client targeting the platform-native default service endpoint.
    pub fn with_default_endpoint() -> Self {
        Self::new(verve_protocol::default_service_endpoint())
    }

    /// Overrides the connect, write, fast-read, and mutation-read timeouts (useful for tests).
    pub fn with_timeouts(
        mut self,
        connect_timeout: Duration,
        write_timeout: Duration,
        fast_read_timeout: Duration,
        mutation_read_timeout: Duration,
    ) -> Self {
        self.connect_timeout = connect_timeout;
        self.write_timeout = write_timeout;
        self.fast_read_timeout = fast_read_timeout;
        self.mutation_read_timeout = mutation_read_timeout;
        self
    }

    /// Returns the configured IPC endpoint path.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn execute(
        &self,
        request: &IpcRequest,
        read_timeout: Duration,
    ) -> Result<(HandshakeSummary, IpcResponse), KernelError> {
        let mut stream = connect_endpoint(&self.endpoint, self.connect_timeout).await?;

        let handshake = IpcRequest::Handshake {
            client_proto_ver: PROTOCOL_VERSION,
        };
        write_frame(&mut stream, &handshake, self.write_timeout).await?;
        let ack = read_frame(&mut stream, self.fast_read_timeout).await?;
        let summary = match ack {
            IpcResponse::HandshakeAck {
                server_proto_ver,
                capabilities,
                service_version,
                feature_flags,
                policy,
                ..
            } => {
                if server_proto_ver != PROTOCOL_VERSION {
                    return Err(map_protocol_error(
                        ProtocolErrorCode::UnsupportedVersion,
                        format!(
                            "service protocol version mismatch: server v{server_proto_ver}, client v{PROTOCOL_VERSION}"
                        ),
                    ));
                }
                HandshakeSummary {
                    server_proto_ver,
                    capabilities,
                    service_version,
                    feature_flags,
                    policy,
                }
            }
            IpcResponse::Error { code, message } => return Err(map_protocol_error(code, message)),
            other => {
                return Err(KernelError::Protocol(format!(
                    "unexpected handshake response from service: {other:?}"
                )));
            }
        };

        write_frame(&mut stream, request, self.write_timeout).await?;
        let response = read_frame(&mut stream, read_timeout).await?;
        match response {
            IpcResponse::Error { code, message } => Err(map_protocol_error(code, message)),
            other => Ok((summary, other)),
        }
    }
}

impl ServiceIpcClient for ProtocolServiceIpcClient {
    fn start_remote<'a>(
        &'a self,
        kernel_id: &'a str,
        bin_path: &'a Path,
        work_dir: &'a Path,
        config_path: &'a Path,
        ctrl_endpoint: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let req = IpcRequest::StartKernel {
                kernel_id: kernel_id.to_owned(),
                bin_path: bin_path.to_string_lossy().into_owned(),
                config_path: config_path.to_string_lossy().into_owned(),
                work_dir: work_dir.to_string_lossy().into_owned(),
                ctrl_endpoint: ctrl_endpoint.to_owned(),
            };
            match self.execute(&req, self.mutation_read_timeout).await?.1 {
                IpcResponse::KernelStarted { pid, .. } => Ok(pid),
                other => Err(KernelError::Protocol(format!(
                    "expected KernelStarted response, got {other:?}"
                ))),
            }
        })
    }

    fn stop_remote<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), KernelError>> + Send + 'a>> {
        Box::pin(async move {
            match self
                .execute(&IpcRequest::StopKernel, self.mutation_read_timeout)
                .await?
                .1
            {
                IpcResponse::Stopped => Ok(()),
                other => Err(KernelError::Protocol(format!(
                    "expected Stopped response, got {other:?}"
                ))),
            }
        })
    }

    fn query_remote_status<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteKernelStatus, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let info = self.query_remote_service_info().await?;
            Ok(info.status)
        })
    }

    fn read_remote_stderr_tail<'a>(
        &'a self,
        max_lines: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let max_lines_u16 = u16::try_from(max_lines).unwrap_or(u16::MAX);
            let req = IpcRequest::ReadStderrTail {
                max_lines: max_lines_u16,
            };
            match self.execute(&req, self.fast_read_timeout).await?.1 {
                IpcResponse::StderrTail { lines } => Ok(lines),
                other => Err(KernelError::Protocol(format!(
                    "expected StderrTail response, got {other:?}"
                ))),
            }
        })
    }

    fn stage_runtime<'a>(
        &'a self,
        config_path: &'a Path,
        work_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StagedRuntimePaths>, KernelError>> + Send + 'a>>
    {
        Box::pin(async move {
            let req = IpcRequest::StageRuntime {
                config_path: config_path.to_path_buf(),
                work_dir: work_dir.to_path_buf(),
            };
            match self.execute(&req, self.mutation_read_timeout).await?.1 {
                IpcResponse::RuntimeStaged {
                    config_path,
                    work_dir,
                } => Ok(Some(StagedRuntimePaths {
                    config_path,
                    work_dir,
                })),
                other => Err(KernelError::Protocol(format!(
                    "expected RuntimeStaged response, got {other:?}"
                ))),
            }
        })
    }

    fn restart_remote<'a>(
        &'a self,
        config_path: Option<&'a Path>,
    ) -> Pin<Box<dyn Future<Output = Result<u32, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let req = IpcRequest::RestartKernel {
                config_path: config_path.map(|p| p.to_string_lossy().into_owned()),
            };
            match self.execute(&req, self.mutation_read_timeout).await?.1 {
                IpcResponse::KernelStarted { pid, .. } => Ok(pid),
                other => Err(KernelError::Protocol(format!(
                    "expected KernelStarted response after restart, got {other:?}"
                ))),
            }
        })
    }

    fn query_remote_service_info<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteServiceInfo, KernelError>> + Send + 'a>> {
        Box::pin(async move {
            let (handshake, resp) = self
                .execute(&IpcRequest::QueryStatus, self.fast_read_timeout)
                .await?;
            match resp {
                IpcResponse::Status(status) => Ok(RemoteServiceInfo {
                    status: RemoteKernelStatus {
                        running: status.running,
                        pid: status.pid,
                        ctrl_endpoint: status.ctrl_endpoint,
                    },
                    protocol_version: Some(handshake.server_proto_ver),
                    service_version: (!handshake.service_version.trim().is_empty())
                        .then_some(handshake.service_version),
                    supports_stage_runtime: handshake.capabilities.supports_stage_runtime,
                    supports_graceful_stop: handshake.capabilities.supports_graceful_stop,
                    feature_flags: handshake.feature_flags,
                    last_exit_reason: status.last_exit_reason,
                    restart_count: status.restart_count,
                    staged_config_path: status.staged_config_path,
                }),
                other => Err(KernelError::Protocol(format!(
                    "expected Status response, got {other:?}"
                ))),
            }
        })
    }
}

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

async fn connect_endpoint(endpoint: &str, timeout: Duration) -> Result<IpcStream, KernelError> {
    tokio::time::timeout(timeout, connect_endpoint_inner(endpoint))
        .await
        .map_err(|_| KernelError::Timeout)?
}

async fn connect_endpoint_inner(endpoint: &str) -> Result<IpcStream, KernelError> {
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;

        let mut attempts = 0u32;
        loop {
            match ClientOptions::new().open(endpoint) {
                Ok(client) => {
                    use std::os::windows::io::AsRawHandle;
                    // Reject pipe-squatting servers: the server must be the SCM-registered
                    // `verve-service` process or run as the current user.
                    verve_sys::verify_named_pipe_server(
                        client.as_raw_handle(),
                        verve_protocol::WINDOWS_SERVICE_NAME,
                    )
                    .map_err(|err| {
                        map_protocol_error(ProtocolErrorCode::Unauthorized, err.to_string())
                    })?;
                    return Ok(client);
                }

                Err(err)
                    if err.raw_os_error() == Some(ERROR_PIPE_BUSY)
                        && attempts < WINDOWS_PIPE_BUSY_MAX_ATTEMPTS =>
                {
                    attempts += 1;
                    tokio::time::sleep(WINDOWS_PIPE_BUSY_RETRY_DELAY).await;
                }
                Err(err) => return Err(KernelError::Io(err)),
            }
        }
    }

    #[cfg(unix)]
    {
        Ok(tokio::net::UnixStream::connect(endpoint).await?)
    }
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    request: &IpcRequest,
    timeout: Duration,
) -> Result<(), KernelError> {
    let bytes = encode_frame(request).map_err(map_codec_error)?;
    tokio::time::timeout(timeout, async {
        writer.write_all(&bytes).await?;
        writer.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| KernelError::Timeout)??;
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    timeout: Duration,
) -> Result<IpcResponse, KernelError> {
    tokio::time::timeout(timeout, read_frame_inner(reader))
        .await
        .map_err(|_| KernelError::Timeout)?
}

async fn read_frame_inner<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<IpcResponse, KernelError> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    let mut read_so_far = 0usize;
    while read_so_far < FRAME_HEADER_LEN {
        let n = reader.read(&mut header[read_so_far..]).await?;
        if n == 0 {
            if read_so_far == 0 {
                return Err(KernelError::Protocol(
                    "IPC server closed connection before sending response".into(),
                ));
            }
            return Err(KernelError::Protocol(
                ProtocolError::TruncatedFrame {
                    expected: FRAME_HEADER_LEN,
                    actual: read_so_far,
                }
                .to_string(),
            ));
        }
        read_so_far += n;
    }

    let payload_len = decode_frame_header(header).map_err(map_codec_error)?;
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload).await?;

    decode_frame_payload(&payload).map_err(map_codec_error)
}

fn map_codec_error(err: ProtocolError) -> KernelError {
    KernelError::Protocol(err.to_string())
}

fn map_protocol_error(code: ProtocolErrorCode, message: String) -> KernelError {
    match code {
        ProtocolErrorCode::NotRunning => KernelError::NotRunning,
        other => KernelError::Protocol(format!("{other:?}: {message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_service_binary_only_accepts_the_sibling_executable() {
        let app_dir = tempfile::TempDir::new().unwrap();
        let path_dir = tempfile::TempDir::new().unwrap();
        let bin_name = if cfg!(windows) {
            "verve-service.exe"
        } else {
            "verve-service"
        };

        // A binary that only exists on PATH must never be selected for elevated execution.
        std::fs::write(path_dir.path().join(bin_name), b"planted").unwrap();
        assert!(OsServiceControlBackend::locate_service_binary_in(app_dir.path()).is_err());

        // A directory with the right name is not a valid service executable either.
        std::fs::create_dir(app_dir.path().join(bin_name)).unwrap();
        assert!(OsServiceControlBackend::locate_service_binary_in(app_dir.path()).is_err());
        std::fs::remove_dir(app_dir.path().join(bin_name)).unwrap();

        std::fs::write(app_dir.path().join(bin_name), b"sibling").unwrap();
        assert_eq!(
            OsServiceControlBackend::locate_service_binary_in(app_dir.path()).unwrap(),
            app_dir.path().join(bin_name)
        );
    }

    #[test]
    fn protocol_error_messages_map_to_actionable_kinds() {
        assert_eq!(
            ServiceErrorKind::parse_protocol_message(
                "UntrustedBinary: kernel binary has SHA-256 abc, which is not approved"
            ),
            ServiceErrorKind::UntrustedBinary
        );
        assert!(ServiceErrorKind::UntrustedBinary.needs_service_repair());
        assert_eq!(
            ServiceErrorKind::parse_protocol_message("Unauthorized: named pipe server is foreign"),
            ServiceErrorKind::Unauthorized
        );
        for code in ProtocolErrorCode::ALL {
            assert_eq!(
                ServiceErrorKind::parse_protocol_message(&format!("{code:?}: x")),
                ServiceErrorKind::from_protocol_code(code)
            );
        }
    }

    #[test]
    fn permission_denied_ipc_io_error_maps_to_unauthorized_requiring_repair() {
        let denied = KernelError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Access is denied. (os error 5)",
        ));
        let kind = ServiceErrorKind::from_kernel_error(&denied);
        assert_eq!(kind, ServiceErrorKind::Unauthorized);
        assert!(kind.needs_service_repair());

        let missing = KernelError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "The system cannot find the file specified. (os error 2)",
        ));
        let missing_kind = ServiceErrorKind::from_kernel_error(&missing);
        assert_eq!(missing_kind, ServiceErrorKind::Unreachable);
        assert!(!missing_kind.needs_service_repair());
    }
}
