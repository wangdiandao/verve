//! Authenticated local IPC transport server and client helpers for `verve-service`.

use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, watch};
use verve_protocol::{
    FRAME_HEADER_LEN, IpcRequest, IpcResponse, ProtocolError, ProtocolErrorCode, decode_frame,
    decode_frame_header, encode_frame,
};

use crate::supervisor::ServiceSupervisor;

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
    let mut frame = vec![0u8; total_len];
    frame[..FRAME_HEADER_LEN].copy_from_slice(&header);

    let mut payload_read = 0usize;
    while payload_read < payload_len {
        let n = reader
            .read(&mut frame[FRAME_HEADER_LEN + payload_read..])
            .await?;
        if n == 0 {
            return Err(IpcError::Protocol(ProtocolError::TruncatedFrame {
                expected: total_len,
                actual: FRAME_HEADER_LEN + payload_read,
            }));
        }
        payload_read += n;
    }

    Ok(Some(decode_frame(&frame)?))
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

async fn reject_unauthorized_stream<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) {
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        read_frame::<_, IpcRequest>(&mut stream),
    )
    .await;
    let resp = IpcResponse::Error {
        code: ProtocolErrorCode::Unauthorized,
        message: "peer credentials rejected".into(),
    };
    let _ = write_frame(&mut stream, &resp).await;
}

async fn handle_client_stream<S>(
    mut stream: S,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let maybe_req = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = read_frame::<S, IpcRequest>(&mut stream) => res,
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
                let _ = write_frame(&mut stream, &err_resp).await;
                break;
            }
        };

        let response = {
            let mut guard = supervisor.lock().await;
            guard.handle_request(request).await
        };

        let close_after_reply = matches!(
            response,
            IpcResponse::Error {
                code: ProtocolErrorCode::UnsupportedVersion,
                ..
            }
        );

        if let Err(err) = write_frame(&mut stream, &response).await {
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
    #[cfg(windows)]
    {
        run_windows_server(endpoint, supervisor, shutdown).await
    }
    #[cfg(unix)]
    {
        run_unix_server(endpoint, supervisor, shutdown).await
    }
}

#[cfg(windows)]
mod windows_security {
    use std::ffi::{OsStr, c_void};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::RawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenIsAppContainer, TokenUser,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// Well-known SID for Windows `LocalSystem` (`NT AUTHORITY\SYSTEM`).
    pub(crate) const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
    /// Well-known SID for `BUILTIN\Administrators`.
    pub(crate) const BUILTIN_ADMINS_SID: &str = "S-1-5-32-544";
    /// Well-known SID for `NT AUTHORITY\ANONYMOUS LOGON`.
    pub(crate) const ANONYMOUS_LOGON_SID: &str = "S-1-5-7";

    /// Verified local peer credentials extracted from a connected Windows Named Pipe client.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct WindowsPeerCredentials {
        /// Client OS process ID reported by `GetNamedPipeClientProcessId`.
        pub(crate) pid: u32,
        /// String form of the client process token's user SID (for example `S-1-5-21-...`).
        pub(crate) user_sid: String,
        /// Whether the client process token runs inside an AppContainer sandbox.
        pub(crate) is_app_container: bool,
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned Win32 handle opened by this module.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    struct LocalAllocBuf(*mut c_void);

    impl Drop for LocalAllocBuf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree`.
                unsafe { LocalFree(self.0 as HLOCAL) };
            }
        }
    }

    /// Owned Win32 `SECURITY_DESCRIPTOR` parsed from an SDDL string.
    pub(crate) struct PipeSecurityDescriptor {
        raw: PSECURITY_DESCRIPTOR,
    }

    // SAFETY: The immutable security descriptor memory allocated by
    // `ConvertStringSecurityDescriptorToSecurityDescriptorW` is thread-safe to read and free.
    unsafe impl Send for PipeSecurityDescriptor {}
    unsafe impl Sync for PipeSecurityDescriptor {}

    impl PipeSecurityDescriptor {
        /// Parses `sddl` via `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        pub(crate) fn from_sddl(sddl: &str) -> io::Result<Self> {
            let wide: Vec<u16> = OsStr::new(sddl)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated UTF-16 and `sd` receives the allocated descriptor.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &raw mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || sd.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { raw: sd })
        }

        /// Builds a `SECURITY_ATTRIBUTES` structure pointing to this descriptor.
        ///
        /// The returned structure borrows `self.raw` and must not outlive `self`.
        pub(crate) fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>())
                    .expect("SECURITY_ATTRIBUTES size fits in u32"),
                lpSecurityDescriptor: self.raw,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for PipeSecurityDescriptor {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe { LocalFree(self.raw as HLOCAL) };
            }
        }
    }

    /// Builds the strict protected Windows SDDL applied to the `verve-service` Named Pipe.
    ///
    /// Security policy:
    /// - `D:P`: Protected DACL (disables inherited ACEs).
    /// - `(D;;GA;;;NU)`: Explicitly denies Network Users (defense-in-depth with `reject_remote_clients`).
    /// - `(A;;GA;;;SY)`: Grants `LocalSystem` full pipe control.
    /// - `(A;;GA;;;BA)`: Grants `BUILTIN\Administrators` full pipe control.
    /// - `(A;;GA;;;<owner_sid>)`: Grants the service process owner full control (supports user-mode
    ///   daemons and non-interactive test runners).
    /// - `(A;;GRGW;;;IU)`: Grants local Interactive desktop users read/write pipe access only (no
    ///   `WRITE_DAC` / `WRITE_OWNER` rights).
    pub(crate) fn build_pipe_sddl(owner_sid: Option<&str>) -> String {
        let mut sddl = String::from("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)");
        if let Some(sid) = owner_sid
            && !sid.is_empty()
            && sid != LOCAL_SYSTEM_SID
            && sid != BUILTIN_ADMINS_SID
        {
            sddl.push_str("(A;;GA;;;");
            sddl.push_str(sid);
            sddl.push(')');
        }
        sddl.push_str("(A;;GRGW;;;IU)");
        sddl
    }

    /// Evaluates whether a connected Windows Named Pipe client is authorized to talk to the server.
    pub(crate) fn is_windows_peer_authorized(
        server_sid: &str,
        peer: &WindowsPeerCredentials,
    ) -> bool {
        if peer.pid == 0 || peer.is_app_container {
            return false;
        }
        if peer.user_sid.is_empty()
            || peer.user_sid == ANONYMOUS_LOGON_SID
            || peer.user_sid.ends_with("-501")
        {
            return false;
        }
        if peer.user_sid == server_sid {
            return true;
        }
        // When running as LocalSystem under Windows SCM, accept local non-anonymous,
        // non-AppContainer user accounts (further restricted by the pipe's SDDL DACL).
        if server_sid == LOCAL_SYSTEM_SID {
            return peer.user_sid.starts_with("S-1-5-");
        }
        // Also permit LocalSystem clients talking to a user-mode daemon.
        peer.user_sid == LOCAL_SYSTEM_SID
    }

    /// Returns the string SID of the current process's user token.
    pub(crate) fn current_process_user_sid() -> io::Result<String> {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not need closing.
        let current_proc = unsafe { GetCurrentProcess() };
        let (sid, _is_app_container) = query_process_token_info(current_proc)?;
        Ok(sid)
    }

    /// Inspects the connected client PID and token credentials for a Windows Named Pipe server handle.
    pub(crate) fn inspect_pipe_peer_credentials(
        pipe_handle: RawHandle,
    ) -> io::Result<WindowsPeerCredentials> {
        let mut client_pid: u32 = 0;
        // SAFETY: `pipe_handle` is a valid connected Named Pipe server handle.
        let ok = unsafe { GetNamedPipeClientProcessId(pipe_handle as HANDLE, &raw mut client_pid) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if client_pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "named pipe client reported zero PID",
            ));
        }

        // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` opens a read-only process handle for token query.
        let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
        if proc_handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let proc_guard = OwnedHandle(proc_handle);

        let (user_sid, is_app_container) = query_process_token_info(proc_guard.0)?;
        Ok(WindowsPeerCredentials {
            pid: client_pid,
            user_sid,
            is_app_container,
        })
    }

    fn query_process_token_info(process: HANDLE) -> io::Result<(String, bool)> {
        let mut token_raw: HANDLE = std::ptr::null_mut();
        // SAFETY: `process` is a valid process handle and `TOKEN_QUERY` is read-only.
        let open_ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token_raw) };
        if open_ok == 0 || token_raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token_raw);

        let mut needed: u32 = 0;
        // SAFETY: Initial size query with null buffer returns required byte count in `needed`.
        unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &raw mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }

        let word_count = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut aligned_buf = vec![0usize; word_count];
        // SAFETY: `aligned_buf` has `align_of::<usize>()` alignment and at least `needed` bytes.
        let info_ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                aligned_buf.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        };
        if info_ok == 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `GetTokenInformation(TokenUser)` populated a valid `TOKEN_USER` at buffer start.
        let token_user = unsafe { &*(aligned_buf.as_ptr().cast::<TOKEN_USER>()) };
        let mut sid_wide_ptr: *mut u16 = std::ptr::null_mut();
        // SAFETY: `token_user.User.Sid` points into `aligned_buf` which remains live.
        let sid_ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &raw mut sid_wide_ptr) };
        if sid_ok == 0 || sid_wide_ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _sid_guard = LocalAllocBuf(sid_wide_ptr.cast());

        let mut len = 0usize;
        // SAFETY: `ConvertSidToStringSidW` produces a NUL-terminated UTF-16 string.
        while unsafe { *sid_wide_ptr.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `sid_wide_ptr` is valid for `len` `u16` elements.
        let slice = unsafe { std::slice::from_raw_parts(sid_wide_ptr, len) };
        let user_sid = String::from_utf16_lossy(slice);

        let mut app_container_flag: u32 = 0;
        let mut ret_len: u32 = 0;
        // SAFETY: `app_container_flag` is a valid `u32` output buffer for `TokenIsAppContainer`.
        let ac_ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenIsAppContainer,
                (&raw mut app_container_flag).cast(),
                u32::try_from(std::mem::size_of::<u32>()).expect("u32 size fits in u32"),
                &raw mut ret_len,
            )
        };
        let is_app_container = ac_ok != 0 && app_container_flag != 0;

        Ok((user_sid, is_app_container))
    }
}

#[cfg(windows)]
fn create_secured_pipe_server(
    endpoint: &str,
    first_instance: bool,
    security_desc: &windows_security::PipeSecurityDescriptor,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut sa = security_desc.security_attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    // SAFETY: `sa` points to a valid `SECURITY_ATTRIBUTES` whose `lpSecurityDescriptor` stays
    // alive throughout this synchronous `CreateNamedPipeW` call.
    unsafe { opts.create_with_security_attributes_raw(endpoint, (&raw mut sa).cast()) }
}

#[cfg(windows)]
async fn run_windows_server(
    endpoint: &str,
    supervisor: Arc<Mutex<ServiceSupervisor>>,
    shutdown: ShutdownSignal,
) -> Result<(), IpcError> {
    use std::os::windows::io::AsRawHandle;

    let server_sid = windows_security::current_process_user_sid()?;
    let sddl = windows_security::build_pipe_sddl(Some(&server_sid));
    let security_desc = windows_security::PipeSecurityDescriptor::from_sddl(&sddl)?;

    let mut server = create_secured_pipe_server(endpoint, true, &security_desc)?;
    let mut shutdown_rx = shutdown.subscribe();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            res = server.connect() => {
                res?;
                let connected = server;
                server = create_secured_pipe_server(endpoint, false, &security_desc)?;

                let authorized =
                    match windows_security::inspect_pipe_peer_credentials(connected.as_raw_handle())
                    {
                        Ok(peer) => {
                            let ok = windows_security::is_windows_peer_authorized(&server_sid, &peer);
                            if !ok {
                                tracing::warn!(
                                    pid = peer.pid,
                                    user_sid = %peer.user_sid,
                                    app_container = peer.is_app_container,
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

                let sup = Arc::clone(&supervisor);
                let conn_shutdown = shutdown.subscribe();
                tokio::spawn(async move {
                    handle_client_stream(connected, sup, conn_shutdown).await;
                });
            }
        }
    }

    Ok(())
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
) -> Result<(), IpcError> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;

    let path = std::path::Path::new(endpoint);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(IpcError::Io(err)),
    }

    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let _cleanup = UnixSocketCleanup(path.to_path_buf());
    let mut shutdown_rx = shutdown.subscribe();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            res = listener.accept() => {
                let (stream, _addr) = res?;
                let authorized = match stream.peer_cred() {
                    Ok(cred) => {
                        // SAFETY: `geteuid()` is always safe to call and returns the process effective UID.
                        let euid = unsafe { libc::geteuid() };
                        cred.uid() == 0 || cred.uid() == euid
                    }
                    Err(_) => false,
                };

                if !authorized {
                    tokio::spawn(async move {
                        reject_unauthorized_stream(stream).await;
                    });
                    continue;
                }

                let sup = Arc::clone(&supervisor);
                let conn_shutdown = shutdown.subscribe();
                tokio::spawn(async move {
                    handle_client_stream(stream, sup, conn_shutdown).await;
                });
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
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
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
    use verve_protocol::{MAX_FRAME_LEN, PROTOCOL_VERSION, PROTOCOL_VERSION_V1};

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
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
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
    async fn live_ipc_rejects_unsupported_version_oversized_corrupt_and_truncated_frames() {
        let (_sock_dir, endpoint) = unique_test_endpoint("negative");
        let supervisor = Arc::new(Mutex::new(
            ServiceSupervisor::new(SecurityPolicy::default()),
        ));
        let shutdown = ShutdownSignal::new();

        let server_sup = Arc::clone(&supervisor);
        let server_shutdown = shutdown.clone();
        let server_ep = endpoint.clone();
        let server_task = tokio::spawn(async move {
            run_ipc_server(&server_ep, server_sup, server_shutdown)
                .await
                .unwrap();
        });

        // 1. Incompatible protocol versions (0 and v1+1) -> UnsupportedVersion error + connection closed.
        for bad_ver in [0u16, PROTOCOL_VERSION_V1 + 1] {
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
            // Server must close the unnegotiated stream after replying with UnsupportedVersion.
            assert!(
                matches!(bad_ver_client.read_response().await, Ok(None) | Err(_)),
                "server should close connection after UnsupportedVersion"
            );
        }

        // 2. Oversized frame header -> InvalidArgument error response.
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

        // 3. Corrupt postcard payload -> InvalidArgument error response.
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

        // 4. Truncated frame followed by immediate disconnect must not disrupt the server.
        let mut truncated_client = connect_with_retry(&endpoint).await;
        truncated_client
            .write_raw(&[0x08, 0x00, 0x00, 0x00, 0x01, 0x02])
            .await
            .unwrap();
        drop(truncated_client);

        // 5. Subsequent valid client must still succeed cleanly.
        let mut good_client = connect_with_retry(&endpoint).await;
        let ack = good_client
            .call(&IpcRequest::Handshake {
                client_proto_ver: PROTOCOL_VERSION_V1,
            })
            .await
            .unwrap();
        assert!(matches!(
            ack,
            IpcResponse::HandshakeAck {
                server_proto_ver: PROTOCOL_VERSION_V1,
                running_pid: None,
                ..
            }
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
        use windows_security::{
            ANONYMOUS_LOGON_SID, LOCAL_SYSTEM_SID, PipeSecurityDescriptor, WindowsPeerCredentials,
            build_pipe_sddl, current_process_user_sid, is_windows_peer_authorized,
        };

        let current_sid =
            current_process_user_sid().expect("current process user SID must be queryable");
        assert!(
            current_sid.starts_with("S-1-"),
            "unexpected SID format: {current_sid}"
        );

        let sddl = build_pipe_sddl(Some(&current_sid));
        assert!(sddl.starts_with("D:P"));
        assert!(sddl.contains("(D;;GA;;;NU)"));
        assert!(sddl.contains("(A;;GA;;;SY)"));
        assert!(sddl.contains("(A;;GA;;;BA)"));
        assert!(sddl.contains("(A;;GRGW;;;IU)"));
        if current_sid != LOCAL_SYSTEM_SID {
            assert!(sddl.contains(&format!("(A;;GA;;;{current_sid})")));
        }

        // Real Win32 SDDL parser must accept our generated SDDL and reject malformed strings.
        let sd = PipeSecurityDescriptor::from_sddl(&sddl)
            .expect("generated Named Pipe SDDL must parse cleanly on Windows");
        let sa = sd.security_attributes();
        assert!(!sa.lpSecurityDescriptor.is_null());
        assert_eq!(sa.bInheritHandle, 0);
        assert!(PipeSecurityDescriptor::from_sddl("NOT_A_VALID_SDDL").is_err());

        let user_a = "S-1-5-21-1000-2000-3000-1001";
        let user_b = "S-1-5-21-1000-2000-3000-1002";
        let guest = "S-1-5-21-1000-2000-3000-501";

        // Same user allowed.
        assert!(is_windows_peer_authorized(
            user_a,
            &WindowsPeerCredentials {
                pid: 1234,
                user_sid: user_a.into(),
                is_app_container: false,
            }
        ));
        // Different user rejected when server is not LocalSystem.
        assert!(!is_windows_peer_authorized(
            user_a,
            &WindowsPeerCredentials {
                pid: 1234,
                user_sid: user_b.into(),
                is_app_container: false,
            }
        ));
        // LocalSystem server allows local non-anonymous, non-AppContainer desktop user.
        assert!(is_windows_peer_authorized(
            LOCAL_SYSTEM_SID,
            &WindowsPeerCredentials {
                pid: 1234,
                user_sid: user_a.into(),
                is_app_container: false,
            }
        ));
        // Anonymous, Guest, AppContainer, and PID 0 are always rejected.
        for bad_peer in [
            WindowsPeerCredentials {
                pid: 1234,
                user_sid: ANONYMOUS_LOGON_SID.into(),
                is_app_container: false,
            },
            WindowsPeerCredentials {
                pid: 1234,
                user_sid: guest.into(),
                is_app_container: false,
            },
            WindowsPeerCredentials {
                pid: 1234,
                user_sid: user_a.into(),
                is_app_container: true,
            },
            WindowsPeerCredentials {
                pid: 0,
                user_sid: user_a.into(),
                is_app_container: false,
            },
        ] {
            assert!(!is_windows_peer_authorized(LOCAL_SYSTEM_SID, &bad_peer));
            assert!(!is_windows_peer_authorized(user_a, &bad_peer));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn live_windows_named_pipe_verifies_sddl_and_peer_credentials() {
        use std::os::windows::io::AsRawHandle;

        let (_dir, endpoint) = unique_test_endpoint("win-cred");
        let server_sid = windows_security::current_process_user_sid().unwrap();
        let sddl = windows_security::build_pipe_sddl(Some(&server_sid));
        let sd = windows_security::PipeSecurityDescriptor::from_sddl(&sddl).unwrap();

        let server = create_secured_pipe_server(&endpoint, true, &sd)
            .expect("creating SDDL-secured Windows Named Pipe must succeed");

        let client_ep = endpoint.clone();
        let client_task = tokio::spawn(async move { LocalIpcClient::connect(&client_ep).await });

        server.connect().await.expect("pipe server accept");
        let _client = client_task
            .await
            .unwrap()
            .expect("same-user client must connect to SDDL-secured pipe");

        let peer = windows_security::inspect_pipe_peer_credentials(server.as_raw_handle())
            .expect("inspecting connected Named Pipe peer credentials must succeed");
        assert_eq!(peer.pid, std::process::id());
        assert_eq!(peer.user_sid, server_sid);
        assert!(!peer.is_app_container);
        assert!(windows_security::is_windows_peer_authorized(
            &server_sid,
            &peer
        ));
    }

    #[tokio::test]
    async fn live_ipc_round_trip_handshake_start_status_stderr_stop() {
        let (_sock_dir, endpoint) = unique_test_endpoint("roundtrip");
        let trusted_dir = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();

        let cfg_path = work_dir.path().join("config.yaml");
        std::fs::write(&cfg_path, b"mixed-port: 7890\n").unwrap();
        let next_cfg_path = work_dir.path().join("next.yaml");
        std::fs::write(&next_cfg_path, b"mixed-port: 7891\n").unwrap();

        let dummy_src = work_dir.path().join("dummy_kernel.rs");
        std::fs::write(
            &dummy_src,
            r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    eprintln!("kernel-boot args={} cfg={}", args.len(), args.get(4).map(String::as_str).unwrap_or(""));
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
        let policy = SecurityPolicy {
            trusted_dirs: vec![PathBuf::from(trusted_dir.path())],
            allowed_sha256_hex: vec![sha256],
        };

        let supervisor = Arc::new(Mutex::new(ServiceSupervisor::new(policy)));
        let shutdown = ShutdownSignal::new();

        let server_sup = Arc::clone(&supervisor);
        let server_shutdown = shutdown.clone();
        let server_ep = endpoint.clone();
        let server_task = tokio::spawn(async move {
            run_ipc_server(&server_ep, server_sup, server_shutdown)
                .await
                .unwrap();
        });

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
                ..
            }
        ));

        // 2. StartKernel
        let started = client
            .call(&IpcRequest::StartKernel {
                kernel_id: "mihomo".into(),
                bin_path: bin_path.to_string_lossy().into_owned(),
                config_path: cfg_path.to_string_lossy().into_owned(),
                work_dir: work_dir.path().to_string_lossy().into_owned(),
                ctrl_endpoint: "pipe://mihomo-ctrl".into(),
            })
            .await
            .unwrap();
        let pid = match started {
            IpcResponse::KernelStarted { pid, ctrl_endpoint } => {
                assert_eq!(ctrl_endpoint, "pipe://mihomo-ctrl");
                pid
            }
            other => panic!("expected KernelStarted, got {other:?}"),
        };

        // 3. QueryStatus, running Handshake reporting active PID, and duplicate StartKernel guard
        let status = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status,
            IpcResponse::Status(ref st) if st.running && st.pid == Some(pid)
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
                ctrl_endpoint: "pipe://mihomo-ctrl".into(),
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
                && tail.len() >= 2
            {
                lines = tail;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(lines.iter().any(|l| l.contains("kernel-boot args=5")));
        assert!(lines.iter().any(|l| l.contains("kernel-ready")));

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
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            restarted_lines.iter().any(|l| l.contains("next.yaml")),
            "expected restarted kernel stderr to mention next.yaml, got {restarted_lines:?}"
        );

        let status_restarted = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status_restarted,
            IpcResponse::Status(ref st) if st.running && st.pid == Some(restarted_pid)
        ));

        // 6. StopKernel
        let stopped = client.call(&IpcRequest::StopKernel).await.unwrap();
        assert_eq!(stopped, IpcResponse::Stopped);

        let status_after = client.call(&IpcRequest::QueryStatus).await.unwrap();
        assert!(matches!(
            status_after,
            IpcResponse::Status(ref st) if !st.running && st.pid.is_none()
        ));

        shutdown.trigger();
        supervisor.lock().await.shutdown().await;
        server_task.await.unwrap();
    }
}
