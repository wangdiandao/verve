//! Windows-specific process supervision, Named Pipe ACLs, SCM dispatch, and path safety checks.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::RawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::process::Command;
use tokio::sync::Mutex;
use windows_service::define_windows_service;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::allowlist::SecurityPolicy;
use crate::ipc::{ShutdownSignal, run_ipc_server};
use crate::os_service::{CliError, WINDOWS_SERVICE_NAME};
use crate::supervisor::ServiceSupervisor;

/// Windows process creation flag suppressing console window flashes when spawning Mihomo.
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Well-known SID for Windows `LocalSystem` (`NT AUTHORITY\SYSTEM`).
pub(crate) const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
/// Well-known SID for `BUILTIN\Administrators`.
pub(crate) const BUILTIN_ADMINS_SID: &str = "S-1-5-32-544";
/// Well-known SID for `NT AUTHORITY\ANONYMOUS LOGON`.
pub(crate) const ANONYMOUS_LOGON_SID: &str = "S-1-5-7";

/// Configures platform-specific child spawn flags for Mihomo on Windows (`CREATE_NO_WINDOW`).
pub(crate) fn configure_kernel_command(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Returns `true` when `canon_path` lies inside an unprivileged user-writable Windows location
/// (such as `%LOCALAPPDATA%`, `%APPDATA%`, `%USERPROFILE%`, `%TEMP%`, `%TMP%`, `%PUBLIC%`,
/// `\Users\`, or `\Windows\Temp\`).
///
/// Running an unpinned binary from these locations under `NT AUTHORITY\SYSTEM` would enable
/// local privilege escalation (LPE) unless explicitly pinned via `--allow-sha256`.
pub(crate) fn is_unprivileged_user_writable_path(canon_path: &Path) -> bool {
    let normalized = normalize_windows_path(canon_path);

    if normalized.contains("\\users\\")
        || normalized.contains("\\windows\\temp\\")
        || normalized.ends_with("\\windows\\temp")
    {
        return true;
    }

    for var in [
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
        "PUBLIC",
    ] {
        if let Some(raw) = std::env::var_os(var)
            && !raw.is_empty()
        {
            let env_path = std::fs::canonicalize(Path::new(&raw))
                .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
            let env_norm = normalize_windows_path(&env_path);
            let env_prefix = env_norm.trim_end_matches('\\');
            if !env_prefix.is_empty()
                && (normalized == env_prefix
                    || normalized
                        .strip_prefix(env_prefix)
                        .is_some_and(|rest| rest.starts_with('\\')))
            {
                return true;
            }
        }
    }

    false
}

fn normalize_windows_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or(raw);
    stripped.to_ascii_lowercase()
}

/// RAII handle to a Windows Job Object configured with `KILL_ON_JOB_CLOSE`.
#[derive(Debug)]
pub(crate) struct KillOnCloseJob(HANDLE);

// SAFETY: Windows Job Object handles are kernel objects safe to send/drop across threads.
unsafe impl Send for KillOnCloseJob {}
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    pub(crate) fn attach(process_handle: RawHandle) -> Result<Self, io::Error> {
        // SAFETY: Null security attributes and unnamed job object are valid for CreateJobObjectW.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `info` is properly initialized for `JobObjectExtendedLimitInformation`.
        let set_ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .expect("job info size fits in u32"),
            )
        };
        if set_ok == 0 {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(job) };
            return Err(err);
        }

        // SAFETY: `job` is valid and `process_handle` belongs to the newly spawned child.
        let assign_ok = unsafe { AssignProcessToJobObject(job, process_handle as HANDLE) };
        if assign_ok == 0 {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(job) };
            return Err(err);
        }

        Ok(Self(job))
    }

    #[cfg(test)]
    pub(crate) fn is_kill_on_close_enabled(&self) -> Result<bool, io::Error> {
        use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned_len: u32 = 0;
        // SAFETY: `self.0` is an owned valid job handle and `info` is sized for the query class.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .expect("job info size fits in u32"),
                &raw mut returned_len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) != 0)
    }

    #[cfg(test)]
    pub(crate) fn contains_pid(&self, pid: u32) -> Result<bool, io::Error> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
        };

        #[repr(C)]
        struct PidListBuffer {
            header: JOBOBJECT_BASIC_PROCESS_ID_LIST,
            extra_pids: [usize; 15],
        }

        let mut buf: PidListBuffer = unsafe { std::mem::zeroed() };
        let mut returned_len: u32 = 0;
        // SAFETY: `self.0` is an owned valid job handle and `buf` is large enough for 16 PIDs.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                (&raw mut buf).cast(),
                u32::try_from(std::mem::size_of::<PidListBuffer>())
                    .expect("pid list buffer size fits in u32"),
                &raw mut returned_len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let count = (buf.header.NumberOfProcessIdsInList as usize).min(16);
        // SAFETY: `ProcessIdList` in `JOBOBJECT_BASIC_PROCESS_ID_LIST` is a trailing flexible
        // array member backed by `PidListBuffer` with 16 `usize` slots total.
        let pids = unsafe { std::slice::from_raw_parts(buf.header.ProcessIdList.as_ptr(), count) };
        Ok(pids.contains(&(pid as usize)))
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Job Object handle from `CreateJobObjectW`.
            unsafe { CloseHandle(self.0) };
        }
    }
}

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
pub(crate) fn is_windows_peer_authorized(server_sid: &str, peer: &WindowsPeerCredentials) -> bool {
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
    if server_sid == LOCAL_SYSTEM_SID {
        return peer.user_sid.starts_with("S-1-5-");
    }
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

/// Creates a Named Pipe server instance protected by `security_desc` and rejecting remote clients.
pub(crate) fn create_secured_pipe_server(
    endpoint: &str,
    first_instance: bool,
    security_desc: &PipeSecurityDescriptor,
) -> io::Result<NamedPipeServer> {
    let mut sa = security_desc.security_attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    // SAFETY: `sa` points to a valid `SECURITY_ATTRIBUTES` whose `lpSecurityDescriptor` stays
    // alive throughout this synchronous `CreateNamedPipeW` call.
    unsafe { opts.create_with_security_attributes_raw(endpoint, (&raw mut sa).cast()) }
}

static WINDOWS_SERVICE_CONFIG: OnceLock<StdMutex<Option<(String, SecurityPolicy)>>> =
    OnceLock::new();

define_windows_service!(ffi_service_main, windows_service_main);

/// Dispatches `verve-service` under the Windows Service Control Manager (SCM).
pub(crate) fn run_windows_service(
    endpoint: String,
    policy: SecurityPolicy,
) -> Result<(), CliError> {
    let slot = WINDOWS_SERVICE_CONFIG.get_or_init(|| StdMutex::new(None));
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some((endpoint, policy));
    service_dispatcher::start(WINDOWS_SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn windows_service_main(_arguments: Vec<OsString>) {
    if let Err(err) = run_service_inner() {
        tracing::error!(error = %err, "Windows service exited with error");
    }
}

fn run_service_inner() -> Result<(), CliError> {
    let (endpoint, policy) = WINDOWS_SERVICE_CONFIG
        .get()
        .and_then(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).take())
        .unwrap_or_else(|| {
            (
                verve_protocol::default_service_endpoint(),
                SecurityPolicy::default(),
            )
        });

    let shutdown = ShutdownSignal::new();
    let handler_shutdown = shutdown.clone();

    let status_handle =
        service_control_handler::register(WINDOWS_SERVICE_NAME, move |control_event| {
            match control_event {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    handler_shutdown.trigger();
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        })?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let server_result = rt.block_on(async move {
        let supervisor = Arc::new(Mutex::new(ServiceSupervisor::new(policy)));
        let res = run_ipc_server(&endpoint, Arc::clone(&supervisor), shutdown).await;
        supervisor.lock().await.shutdown().await;
        res
    });

    let exit_code = if server_result.is_ok() {
        ServiceExitCode::Win32(0)
    } else {
        ServiceExitCode::ServiceSpecific(1)
    };

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    server_result?;
    Ok(())
}
