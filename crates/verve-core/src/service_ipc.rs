//! Length-prefixed `verve-protocol` IPC client and elevated service control backend.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use verve_kernel::{KernelError, RemoteKernelStatus, ServiceIpcClient};
use verve_protocol::{
    FRAME_HEADER_LEN, IpcRequest, IpcResponse, PROTOCOL_VERSION, ProtocolError, ProtocolErrorCode,
    decode_frame_header, decode_frame_payload, encode_frame, is_supported_protocol_version,
};
use verve_sys::{OsPrivilegeElevator, PrivilegeElevator};

use crate::error::CoreError;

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

    fn locate_service_binary() -> PathBuf {
        let bin_name = if cfg!(windows) {
            "verve-service.exe"
        } else {
            "verve-service"
        };

        if let Ok(current) = std::env::current_exe()
            && let Some(dir) = current.parent()
        {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling;
            }
        }

        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }

        PathBuf::from(bin_name)
    }

    async fn run_service_cli_elevated(&self, args: Vec<String>) -> Result<(), CoreError> {
        let bin = Self::locate_service_binary();
        let elevator = Arc::clone(&self.elevator);
        let result = tokio::task::spawn_blocking(move || {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            elevator.run_elevated(&bin, &arg_refs)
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
            self.run_service_cli_elevated(args).await
        })
    }

    fn uninstall_service<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>> {
        Box::pin(async move {
            self.run_service_cli_elevated(vec!["--uninstall".to_owned()])
                .await
        })
    }
}

/// Local IPC client speaking length-prefixed `verve-protocol` v1 frames to `verve-service`.
#[derive(Debug, Clone)]
pub struct ProtocolServiceIpcClient {
    endpoint: String,
}

impl ProtocolServiceIpcClient {
    /// Creates a new IPC client targeting `endpoint` (Named Pipe on Windows, Unix socket on Unix).
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
        }
    }

    /// Creates a new IPC client targeting the platform-native default service endpoint.
    pub fn with_default_endpoint() -> Self {
        Self::new(verve_protocol::default_service_endpoint())
    }

    /// Returns the configured IPC endpoint path.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn execute(&self, request: &IpcRequest) -> Result<IpcResponse, KernelError> {
        let mut stream = connect_endpoint(&self.endpoint).await?;

        let handshake = IpcRequest::Handshake {
            client_proto_ver: PROTOCOL_VERSION,
        };
        write_frame(&mut stream, &handshake).await?;
        let ack = read_frame(&mut stream).await?;
        match ack {
            IpcResponse::HandshakeAck {
                server_proto_ver, ..
            } => {
                if !is_supported_protocol_version(server_proto_ver) {
                    return Err(KernelError::Protocol(format!(
                        "service protocol version mismatch: server {server_proto_ver}, client {PROTOCOL_VERSION}"
                    )));
                }
            }
            IpcResponse::Error { code, message } => return Err(map_protocol_error(code, message)),
            other => {
                return Err(KernelError::Protocol(format!(
                    "unexpected handshake response from service: {other:?}"
                )));
            }
        }

        write_frame(&mut stream, request).await?;
        let response = read_frame(&mut stream).await?;
        match response {
            IpcResponse::Error { code, message } => Err(map_protocol_error(code, message)),
            other => Ok(other),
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
            match self.execute(&req).await? {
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
            match self.execute(&IpcRequest::StopKernel).await? {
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
            match self.execute(&IpcRequest::QueryStatus).await? {
                IpcResponse::Status(status) => Ok(RemoteKernelStatus {
                    running: status.running,
                    pid: status.pid,
                    ctrl_endpoint: status.ctrl_endpoint,
                }),
                other => Err(KernelError::Protocol(format!(
                    "expected Status response, got {other:?}"
                ))),
            }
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
            match self.execute(&req).await? {
                IpcResponse::StderrTail { lines } => Ok(lines),
                other => Err(KernelError::Protocol(format!(
                    "expected StderrTail response, got {other:?}"
                ))),
            }
        })
    }
}

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

async fn connect_endpoint(endpoint: &str) -> Result<IpcStream, KernelError> {
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;

        let mut attempts = 0u8;
        loop {
            match ClientOptions::new().open(endpoint) {
                Ok(client) => return Ok(client),
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 10 => {
                    attempts += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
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
) -> Result<(), KernelError> {
    let bytes = encode_frame(request).map_err(map_codec_error)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<IpcResponse, KernelError> {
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
        _ => KernelError::Protocol(format!("{code:?}: {message}")),
    }
}
