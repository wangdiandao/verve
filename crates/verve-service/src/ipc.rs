//! Authenticated local IPC transport server and client helpers for `verve-service`.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use verve_protocol::{
    FRAME_HEADER_LEN, IpcRequest, IpcResponse, ProtocolError, ProtocolErrorCode,
    decode_frame_header, decode_frame_payload, encode_frame,
};

use crate::supervisor::ServiceSupervisor;

/// Maximum simultaneous client IPC connections handled concurrently.
const MAX_CONCURRENT_CLIENTS: usize = 32;

/// Maximum idle time waiting for the next request frame on an open client connection.
const IDLE_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum time allowed for the supervisor to handle a single IPC request.
const REQUEST_HANDLER_TIMEOUT: Duration = Duration::from_secs(25);

/// Maximum time allowed to write a single response frame back to the client.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Initial backoff after transient accept/pipe creation errors.
const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(50);

/// Maximum backoff after repeated transient accept/pipe creation errors.
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_millis(500);

/// Cooperative shutdown signal shared with the IPC accept loop and active connection handlers.
#[derive(Debug, Clone)]
pub struct ShutdownSignal {
    tx: watch::Sender<bool>,
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownSignal {
    /// Creates a new unsignaled [`ShutdownSignal`].
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }

    /// Triggers shutdown for all tasks observing this signal.
    pub fn trigger(&self) {
        let _ = self.tx.send(true);
    }

    /// Creates a receiver for awaiting shutdown.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

/// Errors produced by the local IPC transport layer.
#[derive(Debug, Error)]
pub enum IpcError {
    /// Framing or serialization error from `verve-protocol`.
    #[error("IPC protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    /// Underlying I/O error.
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Reads a single length-prefixed frame from `reader`, returning `Ok(None)` on clean EOF.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<Option<T>, IpcError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut header = [0u8; FRAME_HEADER_LEN];
    let mut read_so_far = 0usize;
    while read_so_far < FRAME_HEADER_LEN {
        let n = reader.read(&mut header[read_so_far..]).await?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(None);
            }
            return Err(IpcError::Protocol(ProtocolError::TruncatedFrame {
                expected: FRAME_HEADER_LEN,
                actual: read_so_far,
            }));
        }
        read_so_far += n;
    }

    let payload_len = decode_frame_header(header)?;

    let total_len = FRAME_HEADER_LEN + payload_len;
    let mut payload = vec![0u8; payload_len];

    let mut payload_read = 0usize;
    while payload_read < payload_len {
        let n = reader.read(&mut payload[payload_read..]).await?;
        if n == 0 {
            return Err(IpcError::Protocol(ProtocolError::TruncatedFrame {
                expected: total_len,
                actual: FRAME_HEADER_LEN + payload_read,
            }));
        }
        payload_read += n;
    }

    Ok(Some(decode_frame_payload(&payload)?))
}

/// Encodes and writes a single length-prefixed frame to `writer`.
pub async fn write_frame<W, T>(writer: &mut W, message: &T) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_frame(message)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_frame_timed<W, T>(writer: &mut W, message: &T) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    match tokio::time::timeout(WRITE_TIMEOUT, write_frame(writer, message)).await {
        Ok(res) => res,
        Err(_) => Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out writing IPC response frame",
        ))),
    }
}

async fn reject_unauthorized_stream<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) {
    let _ = tokio::time::timeout(
        Duration::from_millis(250),
        read_frame::<_, IpcRequest>(&mut stream),
    )
    .await;
    let resp = IpcResponse::Error {
        code: ProtocolErrorCode::Unauthorized,
        message: "peer credentials rejected".into(),
    };
    let _ = write_frame_timed(&mut stream, &resp).await;
}

async fn reject_overloaded_stream<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) {
    let _ = tokio::time::timeout(
        Duration::from_millis(250),
        read_frame::<_, IpcRequest>(&mut stream),
    )
    .await;
    let resp = IpcResponse::Error {
        code: ProtocolErrorCode::Internal,
        message: "service IPC concurrency limit reached; retry shortly".into(),
    };
    let _ = write_frame_timed(&mut stream, &resp).await;
}

fn is_mutating_request(request: &IpcRequest) -> bool {
    matches!(
        request,
        IpcRequest::StartKernel { .. }
            | IpcRequest::StopKernel
            | IpcRequest::RestartKernel { .. }
            | IpcRequest::StageRuntime { .. }
    )
}

async fn handle_client_stream<S>(
    mut stream: S,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    mut shutdown_rx: watch::Receiver<bool>,
    _permit: OwnedSemaphorePermit,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut handshake_completed = false;

    loop {
        let maybe_req = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = tokio::time::timeout(IDLE_READ_TIMEOUT, read_frame::<S, IpcRequest>(&mut stream)) => {
                match res {
                    Ok(frame_res) => frame_res,
                    Err(_) => {
                        tracing::debug!("closing idle IPC client connection after read timeout");
                        break;
                    }
                }
            }
        };

        let request = match maybe_req {
            Ok(Some(req)) => req,
            Ok(None) => break,
            Err(err) => {
                let code = match &err {
                    IpcError::Protocol(proto_err) => proto_err.error_code(),
                    IpcError::Io(_) => ProtocolErrorCode::InvalidArgument,
                };
                let err_resp = IpcResponse::Error {
                    code,
                    message: err.to_string(),
                };
                let _ = write_frame_timed(&mut stream, &err_resp).await;
                break;
            }
        };

        let response = if !handshake_completed && is_mutating_request(&request) {
            IpcResponse::Error {
                code: ProtocolErrorCode::InvalidArgument,
                message: "Handshake is required before issuing mutating IPC commands".into(),
            }
        } else {
            let sup_ref = Arc::clone(&supervisor);
            match tokio::time::timeout(REQUEST_HANDLER_TIMEOUT, async move {
                let mut guard = sup_ref.lock().await;
                guard.handle_request(request).await
            })
            .await
            {
                Ok(resp) => resp,
                Err(_) => {
                    tracing::error!(
                        timeout_secs = REQUEST_HANDLER_TIMEOUT.as_secs(),
                        "IPC request handler timed out"
                    );
                    IpcResponse::Error {
                        code: ProtocolErrorCode::Internal,
                        message: "IPC request handler timed out".into(),
                    }
                }
            }
        };

        if matches!(response, IpcResponse::HandshakeAck { .. }) {
            handshake_completed = true;
        }

        let close_after_reply = matches!(
            response,
            IpcResponse::Error {
                code: ProtocolErrorCode::UnsupportedVersion,
                ..
            }
        );

        if let Err(err) = write_frame_timed(&mut stream, &response).await {
            tracing::debug!(error = %err, "failed to write IPC response to client");
            break;
        }

        if close_after_reply {
            break;
        }
    }
}

/// Runs the authenticated local IPC server loop at `endpoint` until `shutdown` is triggered.
pub async fn run_ipc_server(
    endpoint: &str,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    shutdown: ShutdownSignal,
) -> Result<(), IpcError> {
    run_ipc_server_with_ready(endpoint, supervisor, shutdown, None).await
}

/// Runs the authenticated local IPC server loop at `endpoint`, firing `ready_tx` only after the
/// underlying Named Pipe or Unix Domain Socket is bound and ready to accept connections.
pub async fn run_ipc_server_with_ready(
    endpoint: &str,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    shutdown: ShutdownSignal,
    ready_tx: Option<oneshot::Sender<()>>,
) -> Result<(), IpcError> {
    #[cfg(windows)]
    {
        run_windows_server(endpoint, supervisor, shutdown, ready_tx).await
    }
    #[cfg(unix)]
    {
        run_unix_server(endpoint, supervisor, shutdown, ready_tx).await
    }
}

async fn sleep_or_shutdown(duration: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = shutdown_rx.changed() => *shutdown_rx.borrow(),
        _ = tokio::time::sleep(duration) => false,
    }
}

#[cfg(windows)]
async fn run_windows_server(
    endpoint: &str,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    shutdown: ShutdownSignal,
    ready_tx: Option<oneshot::Sender<()>>,
) -> Result<(), IpcError> {
    use std::os::windows::io::AsRawHandle;

    use crate::platform::{
        PipeSecurityDescriptor, build_pipe_sddl, create_secured_pipe_server,
        current_process_user_sid, inspect_pipe_peer_credentials, is_windows_peer_authorized,
    };

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_PIPE_BUSY: i32 = 231;
    const FIRST_INSTANCE_MAX_ATTEMPTS: usize = 20;
    const FIRST_INSTANCE_RETRY_DELAY: Duration = Duration::from_millis(100);

    let server_sid = current_process_user_sid()?;
    let owner_sid = supervisor.lock().await.owner().map(str::to_owned);
    let sddl = build_pipe_sddl(&server_sid, owner_sid.as_deref());
    tracing::info!(endpoint, sddl = %sddl, "binding service Named Pipe");
    let security_desc = PipeSecurityDescriptor::from_sddl(&sddl)?;
    let mut shutdown_rx = shutdown.subscribe();

    // Retry creating the first pipe instance with bounded backoff during rapid service restarts
    // when the previous process's pipe handle is still draining in the Windows kernel.
    let mut attempt = 0usize;
    let mut server = loop {
        match create_secured_pipe_server(endpoint, true, &security_desc) {
            Ok(pipe) => break pipe,
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY)
                ) && attempt + 1 < FIRST_INSTANCE_MAX_ATTEMPTS =>
            {
                attempt += 1;
                tracing::warn!(
                    attempt,
                    endpoint,
                    error = %err,
                    "initial Named Pipe creation busy/denied during restart; retrying"
                );
                if sleep_or_shutdown(FIRST_INSTANCE_RETRY_DELAY, &mut shutdown_rx).await {
                    return Ok(());
                }
            }
            Err(err) => return Err(IpcError::Io(err)),
        }
    };

    if let Some(tx) = ready_tx {
        let _ = tx.send(());
    }

    let concurrency = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let mut accept_backoff = ACCEPT_BACKOFF_INITIAL;

    loop {
        let connect_res = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = server.connect() => res,
        };

        match connect_res {
            Ok(()) => {
                accept_backoff = ACCEPT_BACKOFF_INITIAL;
                let connected = server;

                // Recreate the next listening instance immediately; never terminate the daemon
                // on transient pipe creation errors.
                server = match recreate_windows_pipe_instance(
                    endpoint,
                    &security_desc,
                    &mut shutdown_rx,
                )
                .await
                {
                    Some(next) => next,
                    None => break,
                };

                let authorized = match inspect_pipe_peer_credentials(connected.as_raw_handle()) {
                    Ok(peer) => {
                        let ok =
                            is_windows_peer_authorized(&server_sid, owner_sid.as_deref(), &peer);
                        if !ok {
                            tracing::warn!(
                                pid = peer.pid,
                                user_sid = %peer.user_sid,
                                app_container = peer.is_app_container,
                                admin = peer.is_admin,
                                "rejected unauthorized Windows Named Pipe client"
                            );
                        }
                        ok
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to inspect Windows Named Pipe client credentials"
                        );
                        false
                    }
                };

                if !authorized {
                    tokio::spawn(async move {
                        reject_unauthorized_stream(connected).await;
                    });
                    continue;
                }

                match Arc::clone(&concurrency).try_acquire_owned() {
                    Ok(permit) => {
                        let sup = Arc::clone(&supervisor);
                        let conn_shutdown = shutdown.subscribe();
                        tokio::spawn(async move {
                            handle_client_stream(connected, sup, conn_shutdown, permit).await;
                        });
                    }
                    Err(_) => {
                        tracing::warn!(
                            limit = MAX_CONCURRENT_CLIENTS,
                            "rejecting Windows Named Pipe client: concurrency limit reached"
                        );
                        tokio::spawn(async move {
                            reject_overloaded_stream(connected).await;
                        });
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    endpoint,
                    error = %err,
                    backoff_ms = accept_backoff.as_millis() as u64,
                    "transient Named Pipe accept error; backing off and recreating pipe instance"
                );
                if sleep_or_shutdown(accept_backoff, &mut shutdown_rx).await {
                    break;
                }
                accept_backoff = (accept_backoff * 2).min(ACCEPT_BACKOFF_MAX);
                drop(server);
                server = match recreate_windows_pipe_instance(
                    endpoint,
                    &security_desc,
                    &mut shutdown_rx,
                )
                .await
                {
                    Some(next) => next,
                    None => break,
                };
            }
        }
    }

    Ok(())
}

#[cfg(windows)]
async fn recreate_windows_pipe_instance(
    endpoint: &str,
    security_desc: &crate::platform::PipeSecurityDescriptor,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Option<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut backoff = ACCEPT_BACKOFF_INITIAL;
    loop {
        match crate::platform::create_secured_pipe_server(endpoint, false, security_desc) {
            Ok(next) => return Some(next),
            Err(err) => {
                tracing::warn!(
                    endpoint,
                    error = %err,
                    backoff_ms = backoff.as_millis() as u64,
                    "failed to create next Windows Named Pipe instance; retrying"
                );
                if sleep_or_shutdown(backoff, shutdown_rx).await {
                    return None;
                }
                backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX);
            }
        }
    }
}

#[cfg(unix)]
struct UnixSocketCleanup(std::path::PathBuf);

#[cfg(unix)]
impl Drop for UnixSocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
async fn run_unix_server(
    endpoint: &str,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    shutdown: ShutdownSignal,
    ready_tx: Option<oneshot::Sender<()>>,
) -> Result<(), IpcError> {
    use std::io::ErrorKind;
    use tokio::net::UnixListener;

    let path = std::path::Path::new(endpoint);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if path.exists() {
        // Probe whether another live daemon owns this socket before unlinking it.
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => {
                return Err(IpcError::Io(std::io::Error::new(
                    ErrorKind::AddrInUse,
                    format!(
                        "Unix IPC socket '{}' is already served by an active daemon",
                        path.display()
                    ),
                )));
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                let _ = std::fs::remove_file(path);
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "stale Unix socket probe returned non-live error; attempting cleanup"
                );
                let _ = std::fs::remove_file(path);
            }
        }
    }

    // Bind under a restrictive umask (0o077) so the socket is never momentarily world-writable.
    let prev_umask = crate::platform::set_restrictive_umask();
    let bind_res = UnixListener::bind(path);
    crate::platform::restore_umask(prev_umask);
    let listener = bind_res?;

    let owner_uid = supervisor
        .lock()
        .await
        .owner()
        .and_then(|raw| raw.parse::<u32>().ok());
    crate::platform::apply_unix_socket_permissions(path, owner_uid)?;
    let _cleanup = UnixSocketCleanup(path.to_path_buf());

    if let Some(tx) = ready_tx {
        let _ = tx.send(());
    }

    let concurrency = Arc::new(Semaphore::new(MAX_CONCURRENT_CLIENTS));
    let mut shutdown_rx = shutdown.subscribe();
    let mut accept_backoff = ACCEPT_BACKOFF_INITIAL;

    loop {
        let accept_res = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = listener.accept() => res,
        };

        match accept_res {
            Ok((stream, _addr)) => {
                accept_backoff = ACCEPT_BACKOFF_INITIAL;
                let authorized = match stream.peer_cred() {
                    Ok(cred) => {
                        // SAFETY: `geteuid()` is always safe to call and returns the process effective UID.
                        let euid = unsafe { libc::geteuid() };
                        let ok =
                            crate::platform::is_unix_peer_authorized(euid, owner_uid, cred.uid());

                        if !ok {
                            tracing::warn!(
                                peer_uid = cred.uid(),
                                server_euid = euid,
                                "rejected unauthorized Unix socket client"
                            );
                        }
                        ok
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to read Unix socket peer credentials");
                        false
                    }
                };

                if !authorized {
                    tokio::spawn(async move {
                        reject_unauthorized_stream(stream).await;
                    });
                    continue;
                }

                match Arc::clone(&concurrency).try_acquire_owned() {
                    Ok(permit) => {
                        let sup = Arc::clone(&supervisor);
                        let conn_shutdown = shutdown.subscribe();
                        tokio::spawn(async move {
                            handle_client_stream(stream, sup, conn_shutdown, permit).await;
                        });
                    }
                    Err(_) => {
                        tracing::warn!(
                            limit = MAX_CONCURRENT_CLIENTS,
                            "rejecting Unix socket client: concurrency limit reached"
                        );
                        tokio::spawn(async move {
                            reject_overloaded_stream(stream).await;
                        });
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    endpoint,
                    error = %err,
                    backoff_ms = accept_backoff.as_millis() as u64,
                    "transient Unix socket accept error; backing off and continuing"
                );
                if sleep_or_shutdown(accept_backoff, &mut shutdown_rx).await {
                    break;
                }
                accept_backoff = (accept_backoff * 2).min(ACCEPT_BACKOFF_MAX);
            }
        }
    }

    Ok(())
}

/// Connects to a local `verve-service` IPC endpoint for issuing framed requests.
#[cfg(test)]
pub(crate) struct LocalIpcClient {
    #[cfg(windows)]
    stream: tokio::net::windows::named_pipe::NamedPipeClient,
    #[cfg(unix)]
    stream: tokio::net::UnixStream,
}

#[cfg(test)]
impl LocalIpcClient {
    /// Connects to `endpoint` (Named Pipe on Windows, Unix Domain Socket on Unix).
    pub async fn connect(endpoint: &str) -> Result<Self, IpcError> {
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            const ERROR_PIPE_BUSY: i32 = 231;

            let mut attempts = 0u8;
            let stream = loop {
                match ClientOptions::new().open(endpoint) {
                    Ok(client) => break client,
                    Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 10 => {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(err) => return Err(IpcError::Io(err)),
                }
            };
            Ok(Self { stream })
        }
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(endpoint).await?;
            Ok(Self { stream })
        }
    }

    /// Sends a single [`IpcRequest`] and awaits the corresponding [`IpcResponse`].
    pub async fn call(&mut self, request: &IpcRequest) -> Result<IpcResponse, IpcError> {
        write_frame(&mut self.stream, request).await?;
        read_frame(&mut self.stream).await?.ok_or_else(|| {
            IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "IPC server closed connection",
            ))
        })
    }

    /// Writes raw unvalidated bytes directly to the IPC stream for negative framing tests.
    pub async fn write_raw(&mut self, bytes: &[u8]) -> Result<(), IpcError> {
        self.stream.write_all(bytes).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Reads the next framed [`IpcResponse`] from the IPC stream.
    pub async fn read_response(&mut self) -> Result<Option<IpcResponse>, IpcError> {
        read_frame(&mut self.stream).await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;
    use verve_protocol::{
        MAX_FRAME_LEN, PROTOCOL_VERSION, SERVICE_CAP_GRACEFUL_STOP, SERVICE_CAP_KERNEL_SNAPSHOT,
        SERVICE_CAP_OWNER_ONLY_IPC, SERVICE_CAP_STAGE_RUNTIME,
    };

    use super::*;
    use crate::allowlist::SecurityPolicy;

    fn unique_test_endpoint(name: &str) -> (Option<TempDir>, String) {
        #[cfg(windows)]
        {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            (
                None,
                format!(
                    r"\\.\pipe\verve-svc-test-{name}-{}-{nanos}",
                    std::process::id()
                ),
            )
        }
        #[cfg(not(windows))]
        {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join(format!("{name}.sock"));
            (Some(dir), path.to_string_lossy().into_owned())
        }
    }

    async fn connect_with_retry(endpoint: &str) -> LocalIpcClient {
        for _ in 0..40 {
            if let Ok(c) = LocalIpcClient::connect(endpoint).await {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("IPC client failed to connect to live server at {endpoint}");
    }

    #[tokio::test]
    async fn read_frame_handles_eof_truncation_oversize_corrupt_and_smuggled_trailing() {
        // Clean EOF returns Ok(None).
        let (writer, mut reader) = tokio::io::duplex(128);
        drop(writer);
        assert!(
            read_frame::<_, IpcRequest>(&mut reader)
                .await
                .unwrap()
                .is_none()
        );

        // Partial header returns TruncatedFrame.
        let (mut writer, mut reader) = tokio::io::duplex(128);
        writer.write_all(&[0x01, 0x00]).await.unwrap();
        drop(writer);
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut reader).await,
            Err(IpcError::Protocol(ProtocolError::TruncatedFrame {
                expected: FRAME_HEADER_LEN,
                actual: 2,
            }))
        ));

        // Partial payload returns TruncatedFrame (not raw Io UnexpectedEof).
        let (mut writer, mut reader) = tokio::io::duplex(128);
        writer
            .write_all(&[0x05, 0x00, 0x00, 0x00, 0x01, 0x02])
            .await
            .unwrap();
        drop(writer);
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut reader).await,
            Err(IpcError::Protocol(ProtocolError::TruncatedFrame {
                expected: 9,
                actual: 6,
            }))
        ));

        // Oversized header returns FrameTooLarge without allocating the oversized buffer.
        let (mut writer, mut reader) = tokio::io::duplex(128);
        let too_large = u32::try_from(MAX_FRAME_LEN + 1).unwrap().to_le_bytes();
        writer.write_all(&too_large).await.unwrap();
        drop(writer);
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut reader).await,
            Err(IpcError::Protocol(ProtocolError::FrameTooLarge {
                len,
                max: MAX_FRAME_LEN,
            })) if len == MAX_FRAME_LEN + 1
        ));

        // Corrupt payload returns Codec error.
        let (mut writer, mut reader) = tokio::io::duplex(128);
        writer
            .write_all(&[0x01, 0x00, 0x00, 0x00, 0xFF])
            .await
            .unwrap();
        drop(writer);
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut reader).await,
            Err(IpcError::Protocol(ProtocolError::Codec(_)))
        ));

        // Smuggled trailing bytes inside declared payload length return TrailingBytes.
        let (mut writer, mut reader) = tokio::io::duplex(128);
        writer
            .write_all(&[0x03, 0x00, 0x00, 0x00, 0x04, 0xAA, 0xBB])
            .await
            .unwrap();
        drop(writer);
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut reader).await,
            Err(IpcError::Protocol(ProtocolError::TrailingBytes {
                trailing: 2
            }))
        ));
    }

    #[tokio::test]
    async fn live_ipc_rejects_unsupported_version_mutating_before_handshake_and_malformed_frames() {
        let (_sock_dir, endpoint) = unique_test_endpoint("negative");
        let supervisor = Arc::new(Mutex::new(
            ServiceSupervisor::new(SecurityPolicy::default()),
        ));
        let shutdown = ShutdownSignal::new();

        let (ready_tx, ready_rx) = oneshot::channel();
        let server_sup = Arc::clone(&supervisor);
        let server_shutdown = shutdown.clone();
        let server_ep = endpoint.clone();
        let server_task = tokio::spawn(async move {
            run_ipc_server_with_ready(&server_ep, server_sup, server_shutdown, Some(ready_tx))
                .await
                .unwrap();
        });
        ready_rx.await.expect("server must signal readiness");

        // 1. Incompatible protocol versions -> UnsupportedVersion + connection closed.
        for bad_ver in [0u16, PROTOCOL_VERSION + 1, u16::MAX] {
            let mut bad_ver_client = connect_with_retry(&endpoint).await;
            let resp = bad_ver_client
                .call(&IpcRequest::Handshake {
                    client_proto_ver: bad_ver,
                })
                .await
                .unwrap();
            assert!(matches!(
                resp,
                IpcResponse::Error {
                    code: ProtocolErrorCode::UnsupportedVersion,
                    ..
                }
            ));
            assert!(
                matches!(bad_ver_client.read_response().await, Ok(None) | Err(_)),
                "server should close connection after UnsupportedVersion"
            );
        }

        // 2. Mutating requests before Handshake must be rejected with InvalidArgument.
        let mut unshaken = connect_with_retry(&endpoint).await;
        for req in [
            IpcRequest::StopKernel,
            IpcRequest::RestartKernel { config_path: None },
            IpcRequest::StageRuntime {
                config_path: PathBuf::from("active.yaml"),
                work_dir: PathBuf::from("."),
            },
        ] {
            let resp = unshaken.call(&req).await.unwrap();
            assert!(
                matches!(
                    resp,
                    IpcResponse::Error {
                        code: ProtocolErrorCode::InvalidArgument,
                        ref message,
                    } if message.contains("Handshake")
                ),
                "mutating request before Handshake must be rejected: {resp:?}"
            );
        }
        drop(unshaken);

        // 3. Oversized frame header -> InvalidArgument error response.
        let mut oversize_client = connect_with_retry(&endpoint).await;
        let bad_len = u32::try_from(MAX_FRAME_LEN + 1).unwrap().to_le_bytes();
        oversize_client.write_raw(&bad_len).await.unwrap();
        let err_resp = oversize_client
            .read_response()
            .await
            .unwrap()
            .expect("server should reply with FrameTooLarge error");
        assert!(matches!(
            err_resp,
            IpcResponse::Error {
                code: ProtocolErrorCode::InvalidArgument,
                ref message,
            } if message.contains("exceeds maximum")
        ));
        drop(oversize_client);

        // 4. Corrupt postcard payload -> InvalidArgument error response.
        let mut corrupt_client = connect_with_retry(&endpoint).await;
        corrupt_client
            .write_raw(&[0x01, 0x00, 0x00, 0x00, 0xFE])
            .await
            .unwrap();
        let err_resp = corrupt_client
            .read_response()
            .await
            .unwrap()
            .expect("server should reply with codec error");
        assert!(matches!(
            err_resp,
            IpcResponse::Error {
                code: ProtocolErrorCode::InvalidArgument,
                ..
            }
        ));
        drop(corrupt_client);

        // 5. Rapid connect-and-drop & truncated clients must not disrupt the server.
        for _ in 0..5 {
            let client = connect_with_retry(&endpoint).await;
            drop(client);
        }
        let mut truncated_client = connect_with_retry(&endpoint).await;
        truncated_client
            .write_raw(&[0x08, 0x00, 0x00, 0x00, 0x01, 0x02])
            .await
            .unwrap();
        drop(truncated_client);

        // 6. Subsequent valid v2 client must still succeed cleanly.
        let mut good_client = connect_with_retry(&endpoint).await;
        let ack = good_client
            .call(&IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION,
            })
            .await
            .unwrap();
        assert!(matches!(
            ack,
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION,
                running_pid: None,
                ref feature_flags,
                ..
            } if feature_flags.iter().any(|f| f == SERVICE_CAP_STAGE_RUNTIME)
                && feature_flags.iter().any(|f| f == SERVICE_CAP_GRACEFUL_STOP)
                && feature_flags.iter().any(|f| f == SERVICE_CAP_KERNEL_SNAPSHOT)
                && feature_flags.iter().any(|f| f == SERVICE_CAP_OWNER_ONLY_IPC)
        ));
        let status = good_client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(status, IpcResponse::Status(ref st) if !st.running));

        shutdown.trigger();
        supervisor.lock().await.shutdown().await;
        server_task.await.unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_pipe_sddl_and_peer_authorization_policy() {
        use crate::platform::{
            BUILTIN_ADMINS_SID, HARDENED_PIPE_CLIENT_ACCESS_HEX, LOCAL_SYSTEM_SID,
            PipeSecurityDescriptor, WindowsPeerCredentials, build_kernel_pipe_sddl,
            build_pipe_sddl, current_process_user_sid, is_windows_peer_authorized,
            parse_flag_values_from_command_line, parse_owner_from_command_line,
            resolve_windows_install_allowlist, resolve_windows_install_owner,
        };

        let current_sid =
            current_process_user_sid().expect("current process user SID must be queryable");
        assert!(
            current_sid.starts_with("S-1-"),
            "unexpected SID format: {current_sid}"
        );

        let owner = "S-1-5-21-1000-2000-3000-1001";
        let other_user = "S-1-5-21-1000-2000-3000-1002";
        let entra_user = "S-1-12-1-1000-2000-3000-4000";

        // SYSTEM service with an owner: SY + BA full control, owner gets the hardened mask, and
        // nobody else (no Authenticated Users / Everyone / Interactive ACE).
        let sddl = build_pipe_sddl(LOCAL_SYSTEM_SID, Some(owner));
        assert_eq!(
            sddl,
            format!(
                "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;{HARDENED_PIPE_CLIENT_ACCESS_HEX};;;{owner})"
            )
        );
        for broad in [";;;AU)", ";;;WD)", ";;;IU)", ";;;BU)"] {
            assert!(
                !sddl.contains(broad),
                "pipe SDDL must not grant {broad}: {sddl}"
            );
        }
        // SYSTEM service without an owner fails closed to SYSTEM + Administrators only.
        assert_eq!(
            build_pipe_sddl(LOCAL_SYSTEM_SID, None),
            "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)"
        );
        // Invalid owner strings are never spliced into the SDDL.
        assert_eq!(
            build_pipe_sddl(LOCAL_SYSTEM_SID, Some("AU)(A;;GA;;;WD")),
            "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)"
        );
        // Unprivileged `--daemon`: the server account keeps GA to create pipe instances.
        let daemon_sddl = build_pipe_sddl(&current_sid, None);
        if current_sid != LOCAL_SYSTEM_SID {
            assert!(daemon_sddl.contains(&format!("(A;;GA;;;{current_sid})")));
        }

        // Kernel controller pipe: owner only, never Authenticated Users.
        let kernel_sddl = build_kernel_pipe_sddl(Some(owner));
        assert_eq!(
            kernel_sddl,
            format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{HARDENED_PIPE_CLIENT_ACCESS_HEX};;;{owner})")
        );

        // Real Win32 SDDL parser must accept every generated descriptor.
        for candidate in [&sddl, &daemon_sddl, &kernel_sddl] {
            let sd = PipeSecurityDescriptor::from_sddl(candidate)
                .expect("generated Named Pipe SDDL must parse cleanly on Windows");
            let sa = sd.security_attributes();
            assert!(!sa.lpSecurityDescriptor.is_null());
            assert_eq!(sa.bInheritHandle, 0);
        }
        assert!(PipeSecurityDescriptor::from_sddl("NOT_A_VALID_SDDL").is_err());

        let peer = |sid: &str, is_admin: bool| WindowsPeerCredentials {
            pid: 1234,
            user_sid: sid.into(),
            is_app_container: false,
            is_admin,
        };

        // SYSTEM service: owner, SYSTEM, and elevated admins allowed; other users rejected.
        assert!(is_windows_peer_authorized(
            LOCAL_SYSTEM_SID,
            Some(owner),
            &peer(owner, false)
        ));
        assert!(is_windows_peer_authorized(
            LOCAL_SYSTEM_SID,
            Some(owner),
            &peer(LOCAL_SYSTEM_SID, false)
        ));
        assert!(is_windows_peer_authorized(
            LOCAL_SYSTEM_SID,
            Some(owner),
            &peer(other_user, true)
        ));
        for rejected in [other_user, entra_user, "S-1-5-19", "S-1-5-7"] {
            assert!(
                !is_windows_peer_authorized(LOCAL_SYSTEM_SID, Some(owner), &peer(rejected, false)),
                "non-owner non-admin peer {rejected} must be rejected"
            );
        }
        // Without an owner only SYSTEM and elevated admins are admitted.
        assert!(!is_windows_peer_authorized(
            LOCAL_SYSTEM_SID,
            None,
            &peer(owner, false)
        ));
        // Unprivileged daemon admits its own account.
        assert!(is_windows_peer_authorized(owner, None, &peer(owner, false)));
        assert!(!is_windows_peer_authorized(
            owner,
            None,
            &peer(other_user, false)
        ));
        // AppContainer and PID 0 are always rejected, even for the owner / admins.
        for bad in [
            WindowsPeerCredentials {
                is_app_container: true,
                ..peer(owner, true)
            },
            WindowsPeerCredentials {
                pid: 0,
                ..peer(owner, true)
            },
        ] {
            assert!(!is_windows_peer_authorized(
                LOCAL_SYSTEM_SID,
                Some(owner),
                &bad
            ));
        }

        // Owner is recovered from a registered SCM command line for installer-driven reinstalls.
        assert_eq!(
            parse_owner_from_command_line(&format!(
                r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --owner {owner} --trusted-dir "C:\Program Files\Verve""#
            ))
            .as_deref(),
            Some(owner)
        );
        assert_eq!(
            parse_owner_from_command_line(
                r"C:\ProgramData\Verve\service\verve-service.exe --windows-service --owner AU"
            ),
            None
        );
        assert_eq!(
            parse_owner_from_command_line(r"C:\verve-service.exe --windows-service"),
            None
        );

        // Explicit `--owner` takes precedence; otherwise existing SCM `--owner` is preserved;
        // otherwise a legacy/fresh UAC-elevated install backfills the installing user's SID
        // (while refusing to record `LocalSystem` or `BUILTIN\Administrators` as owner).
        let installer_sid = "S-1-5-21-1000-2000-3000-1002";
        let existing_with_owner = format!(
            r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --owner {owner}"#
        );
        let legacy_without_owner = r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --trusted-dir "C:\Program Files\Verve""#;
        assert_eq!(
            resolve_windows_install_owner(
                Some(installer_sid.to_owned()),
                Some(&existing_with_owner),
                Some(owner),
            )
            .as_deref(),
            Some(installer_sid)
        );
        assert_eq!(
            resolve_windows_install_owner(None, Some(&existing_with_owner), Some(installer_sid))
                .as_deref(),
            Some(owner)
        );
        assert_eq!(
            resolve_windows_install_owner(None, Some(legacy_without_owner), Some(installer_sid))
                .as_deref(),
            Some(installer_sid)
        );
        assert_eq!(
            resolve_windows_install_owner(None, Some(legacy_without_owner), Some(LOCAL_SYSTEM_SID)),
            None
        );
        assert_eq!(
            resolve_windows_install_owner(
                None,
                Some(legacy_without_owner),
                Some(BUILTIN_ADMINS_SID)
            ),
            None
        );

        // Quoted paths with spaces parse cleanly from SCM command lines.
        let quoted_cmd = r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --trusted-dir "D:\Program Files\Verve" --trusted-dir "E:\Custom Mihomo" --allow-sha256 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"#;
        assert_eq!(
            parse_flag_values_from_command_line(quoted_cmd, "--trusted-dir"),
            vec![
                r"D:\Program Files\Verve".to_owned(),
                r"E:\Custom Mihomo".to_owned()
            ]
        );

        // Installer-driven upgrade in a user-writable directory auto-pins sibling mihomo.exe,
        // and preserves existing external custom trusted directories + their hashes.
        let user_install = tempfile::TempDir::new().unwrap();
        let custom_dir = tempfile::TempDir::new().unwrap();
        let old_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let new_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let prev_cmd = format!(
            r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --owner {owner} --trusted-dir "{}" --trusted-dir "{}" --allow-sha256 {old_hash}"#,
            user_install.path().display(),
            custom_dir.path().display(),
        );
        let (trusted, hashes) = resolve_windows_install_allowlist(
            vec![user_install.path().to_path_buf()],
            Vec::new(),
            true,
            Some(&prev_cmd),
            Some(user_install.path()),
            Some(new_hash),
        );
        assert_eq!(trusted.len(), 2);
        assert_eq!(hashes, vec![new_hash.to_owned(), old_hash.to_owned()]);

        // Standard non-user-writable Program Files upgrade with no prior pin keeps hashes empty.
        let pf_dir = PathBuf::from(r"C:\Program Files\Verve");
        let (pf_trusted, pf_hashes) = resolve_windows_install_allowlist(
            vec![pf_dir.clone()],
            Vec::new(),
            true,
            Some(legacy_without_owner),
            Some(&pf_dir),
            Some(new_hash),
        );
        assert_eq!(pf_trusted, vec![pf_dir]);
        assert!(pf_hashes.is_empty());

        // Non-ProgramFiles upgrade (e.g. D:\Program Files\Verve) that previously had a pin
        // refreshes the pin to the newly installed sibling mihomo.exe digest.
        let d_dir = PathBuf::from(r"D:\Program Files\Verve");
        let prev_d_cmd = format!(
            r#"C:\ProgramData\Verve\service\verve-service.exe --windows-service --owner {owner} --trusted-dir "D:\Program Files\Verve" --allow-sha256 {old_hash}"#,
        );
        let (d_trusted, d_hashes) = resolve_windows_install_allowlist(
            vec![d_dir.clone()],
            Vec::new(),
            true,
            Some(&prev_d_cmd),
            Some(&d_dir),
            Some(new_hash),
        );
        assert_eq!(d_trusted, vec![d_dir]);
        assert_eq!(d_hashes, vec![new_hash.to_owned()]);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn live_windows_named_pipe_verifies_sddl_and_peer_credentials() {
        use std::os::windows::io::AsRawHandle;

        use crate::platform::{
            PipeSecurityDescriptor, build_pipe_sddl, create_secured_pipe_server,
            current_process_user_sid, inspect_pipe_peer_credentials, is_windows_peer_authorized,
        };

        let (_dir, endpoint) = unique_test_endpoint("win-cred");
        let server_sid = current_process_user_sid().unwrap();
        let sddl = build_pipe_sddl(&server_sid, None);
        let sd = PipeSecurityDescriptor::from_sddl(&sddl).unwrap();

        let server = create_secured_pipe_server(&endpoint, true, &sd)
            .expect("creating SDDL-secured Windows Named Pipe must succeed");

        let client_ep = endpoint.clone();
        let client_task = tokio::spawn(async move { LocalIpcClient::connect(&client_ep).await });

        server.connect().await.expect("pipe server accept");
        let _client = client_task
            .await
            .unwrap()
            .expect("same-user client must connect to SDDL-secured pipe");

        let peer = inspect_pipe_peer_credentials(server.as_raw_handle())
            .expect("inspecting connected Named Pipe peer credentials must succeed");
        assert_eq!(peer.pid, std::process::id());
        assert_eq!(peer.user_sid, server_sid);
        assert!(!peer.is_app_container);
        assert!(is_windows_peer_authorized(&server_sid, None, &peer));
    }

    #[cfg(windows)]
    #[test]
    fn windows_replace_file_with_displace_and_sweep_cleans_old_displaced_files() {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("verve-service.exe");
        let staged = dir.path().join("verve-service.exe.staging");
        let stale_displaced = dir.path().join("verve-service.exe.old.displaced");

        std::fs::write(&dest, b"old-binary").unwrap();
        std::fs::write(&staged, b"new-binary").unwrap();
        std::fs::write(&stale_displaced, b"stale").unwrap();

        crate::platform::sweep_displaced_binaries(dir.path());
        assert!(!stale_displaced.exists());

        crate::platform::replace_file_with_displace(&staged, &dest)
            .expect("replace_file_with_displace must replace unlocked binary");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-binary");
        assert!(!staged.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_ensure_protected_dir_rejects_parent_junction_and_install_omits_log_file() {
        let base = TempDir::new().unwrap();
        let target = base.path().join("real-target");
        std::fs::create_dir_all(&target).unwrap();
        let junction = base.path().join("verve-junction");

        // `mklink /J` creates a Windows directory junction without requiring SeCreateSymbolicLinkPrivilege.
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .expect("mklink /J must run");
        assert!(
            status.success(),
            "creating test directory junction must succeed"
        );

        let nested = junction.join("service").join("sub");
        let err = crate::platform::ensure_protected_dir(&nested)
            .expect_err("ensure_protected_dir must reject directory beneath a parent junction");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let log_err = crate::open_rotating_log_file(&junction.join("verve-service.log"))
            .expect_err("open_rotating_log_file must reject log inside a junction directory");
        assert_eq!(log_err.kind(), std::io::ErrorKind::PermissionDenied);

        // Verify installed Windows service launch arguments NEVER forward `--log-file`.
        let launch_args = crate::platform::build_windows_service_launch_arguments(
            Some(r"\\.\pipe\verve-service"),
            &[PathBuf::from(r"C:\Program Files\Verve")],
            &[],
            None,
            Some("S-1-5-21-1000-2000-3000-1001"),
        );
        assert!(launch_args.iter().any(|a| a == "--windows-service"));
        assert!(
            launch_args
                .windows(2)
                .any(|w| w[0] == "--owner" && w[1] == "S-1-5-21-1000-2000-3000-1001")
        );
        assert!(
            !launch_args.iter().any(|a| a == "--log-file"),
            "registered service launch_arguments must never include installer --log-file"
        );
    }

    #[tokio::test]
    async fn live_ipc_round_trip_handshake_stage_start_status_stderr_restart_stop() {
        let (_sock_dir, endpoint) = unique_test_endpoint("roundtrip");
        let trusted_dir = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();

        let cfg_path = work_dir.path().join("config.yaml");
        std::fs::write(&cfg_path, b"mixed-port: 7890\n").unwrap();
        let next_cfg_path = work_dir.path().join("next.yaml");
        std::fs::write(&next_cfg_path, b"mixed-port: 7891\n").unwrap();
        std::fs::write(work_dir.path().join("wintun.dll"), b"untrusted-dll").unwrap();

        let dummy_src = work_dir.path().join("dummy_kernel.rs");
        std::fs::write(
            &dummy_src,
            r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    let sddl = std::env::var("LISTEN_NAMEDPIPE_SDDL").unwrap_or_default();
    eprintln!("kernel-boot args={} cfg={} cwd={} sddl={}", args.len(), args.get(4).map(String::as_str).unwrap_or(""), cwd, sddl);
    let tmp = std::env::var("TEMP").or_else(|_| std::env::var("TMPDIR")).unwrap_or_default();
    let leaked = std::env::var_os("CARGO_MANIFEST_DIR").is_some();
    eprintln!("kernel-env tmp={} leaked={} ctl={}", tmp, leaked, args[5..].join(" "));
    eprintln!("kernel-ready");
    std::thread::sleep(std::time::Duration::from_secs(30));
}
"#,
        )
        .unwrap();

        #[cfg(windows)]
        let bin_name = "mihomo-dummy.exe";
        #[cfg(not(windows))]
        let bin_name = "mihomo-dummy";
        let bin_path = trusted_dir.path().join(bin_name);

        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compile = std::process::Command::new(rustc)
            .arg(&dummy_src)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("rustc must compile dummy test kernel");
        assert!(
            compile.status.success(),
            "failed to compile dummy kernel: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let sha256 = crate::allowlist::compute_sha256_hex(&bin_path).unwrap();
        #[cfg(windows)]
        let owner = crate::platform::current_process_user_sid().ok();
        #[cfg(unix)]
        // SAFETY: `getuid()` is always safe to call.
        let owner = Some(unsafe { libc::getuid() }.to_string());
        let policy = SecurityPolicy {
            trusted_dirs: vec![PathBuf::from(trusted_dir.path())],
            allowed_sha256_hex: vec![sha256],
            owner: owner.clone(),
        };

        let supervisor = Arc::new(Mutex::new(ServiceSupervisor::new(policy)));
        let shutdown = ShutdownSignal::new();

        let (ready_tx, ready_rx) = oneshot::channel();
        let server_sup = Arc::clone(&supervisor);
        let server_shutdown = shutdown.clone();
        let server_ep = endpoint.clone();
        let server_task = tokio::spawn(async move {
            run_ipc_server_with_ready(&server_ep, server_sup, server_shutdown, Some(ready_tx))
                .await
                .unwrap();
        });
        ready_rx.await.expect("server must signal readiness");

        let mut client = connect_with_retry(&endpoint).await;

        // 1. Handshake
        let ack = client
            .call(&IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION,
            })
            .await
            .unwrap();
        assert!(matches!(
            ack,
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION,
                running_pid: None,
                ref service_version,
                ..
            } if !service_version.is_empty()
        ));

        // 1b. StageRuntime into service-private runtime directory
        let staged = client
            .call(&IpcRequest::StageRuntime {
                config_path: cfg_path.clone(),
                work_dir: work_dir.path().to_path_buf(),
            })
            .await
            .unwrap();
        match staged {
            IpcResponse::RuntimeStaged {
                config_path: staged_cfg,
                work_dir: staged_dir,
            } => {
                assert!(staged_cfg.is_file());
                assert!(staged_dir.is_dir());
                assert!(!staged_dir.join("wintun.dll").exists());
            }
            other => panic!("expected RuntimeStaged, got {other:?}"),
        }

        // 2. StartKernel
        let started = client
            .call(&IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: bin_path.to_string_lossy().into_owned(),
                config_path: cfg_path.to_string_lossy().into_owned(),
                work_dir: work_dir.path().to_string_lossy().into_owned(),
                ctrl_endpoint: crate::allowlist::TEST_CTRL_ENDPOINT.into(),
            })
            .await
            .unwrap();
        let pid = match started {
            IpcResponse::KernelStarted { pid, ctrl_endpoint } => {
                assert_eq!(ctrl_endpoint, crate::allowlist::TEST_CTRL_ENDPOINT);
                pid
            }
            other => panic!("expected KernelStarted, got {other:?}"),
        };

        // 3. QueryStatus, running Handshake reporting active PID, and duplicate StartKernel guard
        let status = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status,
            IpcResponse::Status(ref st)
                if st.running
                    && st.pid == Some(pid)
                    && st.restart_count == 0
                    && st.staged_config_path.is_some()
        ));

        let ack_running = client
            .call(&IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION,
            })
            .await
            .unwrap();
        assert!(matches!(
            ack_running,
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION,
                running_pid: Some(active_pid),
                ..
            } if active_pid == pid
        ));

        let dup_start = client
            .call(&IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: bin_path.to_string_lossy().into_owned(),
                config_path: cfg_path.to_string_lossy().into_owned(),
                work_dir: work_dir.path().to_string_lossy().into_owned(),
                ctrl_endpoint: crate::allowlist::TEST_CTRL_ENDPOINT.into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            dup_start,
            IpcResponse::Error {
                code: ProtocolErrorCode::AlreadyRunning,
                ..
            }
        ));

        // 4. ReadStderrTail (poll briefly until stderr lines are captured)
        let mut lines = Vec::new();
        for _ in 0..40 {
            if let IpcResponse::StderrTail { lines: tail } = client
                .call(&IpcRequest::ReadStderrTail { max_lines: 10 })
                .await
                .unwrap()
                && tail.len() >= 3
            {
                lines = tail;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        #[cfg(windows)]
        let expected_boot = "kernel-boot args=9";
        #[cfg(not(windows))]
        let expected_boot = "kernel-boot args=7";
        assert!(
            lines.iter().any(|l| l.contains(expected_boot)),
            "kernel must receive the fixed argument template: {lines:?}"
        );
        // The kernel starts from a scrubbed environment (no inherited test-runner variables),
        // with its temp dir inside the runtime dir and the controller pinned via flags.
        let runtime_tmp = supervisor
            .lock()
            .await
            .runtime_dir()
            .join("tmp")
            .display()
            .to_string()
            .to_ascii_lowercase();
        let env_line = lines
            .iter()
            .find(|l| l.contains("kernel-env"))
            .unwrap_or_else(|| panic!("kernel-env line missing: {lines:?}"));
        assert!(env_line.contains("leaked=false"), "{env_line}");
        assert!(
            env_line
                .to_ascii_lowercase()
                .contains(&format!("tmp={runtime_tmp}")),
            "{env_line} vs {runtime_tmp}"
        );
        #[cfg(windows)]
        assert!(
            env_line.contains(&format!(
                "ctl=-ext-ctl-pipe {} -ext-ctl-unix ",
                crate::allowlist::TEST_CTRL_ENDPOINT
            )),
            "{env_line}"
        );
        #[cfg(not(windows))]
        assert!(
            env_line.contains(&format!(
                "ctl=-ext-ctl-unix {}",
                crate::allowlist::TEST_CTRL_ENDPOINT
            )),
            "{env_line}"
        );
        assert!(lines.iter().any(|l| l.contains("kernel-ready")));
        // The spawned image is the protected snapshot, not the caller-supplied source binary,
        // and its working directory is the protected kernel directory.
        let kernel_dir = supervisor.lock().await.runtime_dir().join("kernel");
        let snapshot = kernel_dir.join(crate::allowlist::KERNEL_SNAPSHOT_FILE_NAME);
        assert!(
            snapshot.is_file(),
            "kernel snapshot must exist: {}",
            snapshot.display()
        );
        let kernel_dir_name = kernel_dir.display().to_string().to_ascii_lowercase();
        assert!(
            lines.iter().any(|l| l
                .to_ascii_lowercase()
                .contains(&format!("cwd={kernel_dir_name}"))),
            "kernel must run from the protected snapshot directory: {lines:?}"
        );
        #[cfg(windows)]
        {
            let expected_sddl = crate::platform::build_kernel_pipe_sddl(owner.as_deref());
            assert!(!expected_sddl.contains(";;;AU)"));
            assert!(
                lines.iter().any(|l| l.contains(&expected_sddl)),
                "Windows child must inherit owner-only LISTEN_NAMEDPIPE_SDDL: {lines:?}"
            );
        }

        // 4b. Swapping the source binary after start must not affect the running snapshot, and a
        // restart with the unapproved binary is refused while the current kernel stays online.
        let original_source = std::fs::read(&bin_path).unwrap();
        std::fs::write(&bin_path, b"swapped-after-verification").unwrap();
        let refused = client
            .call(&IpcRequest::RestartKernel { config_path: None })
            .await
            .unwrap();
        assert!(
            matches!(
                refused,
                IpcResponse::Error {
                    code: ProtocolErrorCode::UntrustedBinary,
                    ref message,
                } if message.contains("repair")
            ),
            "restart with swapped binary must be refused: {refused:?}"
        );
        let still_running = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            still_running,
            IpcResponse::Status(ref st) if st.running && st.pid == Some(pid)
        ));
        std::fs::write(&bin_path, &original_source).unwrap();

        // 5. RestartKernel with invalid config preserves active process, then valid config restarts.
        let missing_cfg = work_dir.path().join("missing.yaml");
        let restart_err = client
            .call(&IpcRequest::RestartKernel {
                config_path: Some(missing_cfg.to_string_lossy().into_owned()),
            })
            .await
            .unwrap();
        assert!(matches!(
            restart_err,
            IpcResponse::Error {
                code: ProtocolErrorCode::InvalidArgument,
                ..
            }
        ));

        let restarted = client
            .call(&IpcRequest::RestartKernel {
                config_path: Some(next_cfg_path.to_string_lossy().into_owned()),
            })
            .await
            .unwrap();
        let restarted_pid = match restarted {
            IpcResponse::KernelStarted { pid: new_pid, .. } => new_pid,
            other => panic!("expected KernelStarted on restart, got {other:?}"),
        };

        let mut restarted_lines = Vec::new();
        for _ in 0..40 {
            if let IpcResponse::StderrTail { lines: tail } = client
                .call(&IpcRequest::ReadStderrTail { max_lines: 10 })
                .await
                .unwrap()
                && tail.iter().any(|l| l.contains("next.yaml"))
            {
                restarted_lines = tail;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            restarted_lines.iter().any(|l| l.contains("next.yaml")),
            "expected restarted kernel stderr to mention next.yaml, got {restarted_lines:?}"
        );

        let status_restarted = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status_restarted,
            IpcResponse::Status(ref st)
                if st.running && st.pid == Some(restarted_pid) && st.restart_count == 1
        ));

        // 6. StopKernel
        let stopped = client.call(&IpcRequest::StopKernel).await.unwrap();
        assert_eq!(stopped, IpcResponse::Stopped);

        let status_after = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status_after,
            IpcResponse::Status(ref st)
                if !st.running && st.pid.is_none() && st.last_exit_reason.is_some()
        ));

        shutdown.trigger();
        supervisor.lock().await.shutdown().await;
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn early_crash_surfaces_stderr_in_spawn_failed_and_status() {
        let trusted_dir = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let cfg_path = work_dir.path().join("active.yaml");
        std::fs::write(&cfg_path, b"mixed-port: 7890\n").unwrap();

        let crash_src = work_dir.path().join("crash_kernel.rs");
        std::fs::write(
            &crash_src,
            r#"
fn main() {
    eprintln!("fatal: port 7890 already in use");
    std::process::exit(42);
}
"#,
        )
        .unwrap();

        #[cfg(windows)]
        let bin_name = "mihomo-crash.exe";
        #[cfg(not(windows))]
        let bin_name = "mihomo-crash";
        let bin_path = trusted_dir.path().join(bin_name);

        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compile = std::process::Command::new(rustc)
            .arg(&crash_src)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("rustc must compile crashing test kernel");
        assert!(compile.status.success());

        let sha256 = crate::allowlist::compute_sha256_hex(&bin_path).unwrap();
        let mut sup = ServiceSupervisor::new(SecurityPolicy {
            trusted_dirs: vec![trusted_dir.path().to_path_buf()],
            allowed_sha256_hex: vec![sha256],
            owner: None,
        });

        let resp = sup
            .handle_request(IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: bin_path.to_string_lossy().into_owned(),
                config_path: cfg_path.to_string_lossy().into_owned(),
                work_dir: work_dir.path().to_string_lossy().into_owned(),
                ctrl_endpoint: crate::allowlist::TEST_CTRL_ENDPOINT.into(),
            })
            .await;
        assert!(
            matches!(
                resp,
                IpcResponse::Error {
                    code: ProtocolErrorCode::SpawnFailed,
                    ref message,
                } if message.contains("port 7890 already in use")
            ),
            "immediate crash must surface stderr in SpawnFailed: {resp:?}"
        );

        let status = sup.handle_request(IpcRequest::QueryStatus).await;
        assert!(matches!(
            status,
            IpcResponse::Status(ref st)
                if !st.running
                    && st
                        .last_exit_reason
                        .as_deref()
                        .is_some_and(|r| r.contains("port 7890 already in use"))
        ));
    }
}
