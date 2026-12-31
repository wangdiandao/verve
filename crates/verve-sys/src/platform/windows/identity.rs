//! Windows account identity (user SID, session id) and Named Pipe server verification.

use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::RawHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_SERVICE_DOES_NOT_EXIST,
    HANDLE, HLOCAL, LocalFree,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenSessionId, TokenUser,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW,
    QueryServiceStatusEx, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_AUTO_START,
    SERVICE_DISABLED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING, SERVICE_STOPPED,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::identity::WindowsServiceScmState;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 handle opened by this module.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct ScHandle(windows_sys::Win32::System::Services::SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned SCM handle opened by this module.
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn open_process_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is a valid process handle; `TOKEN_QUERY` is read-only.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 || token.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(token))
}

fn token_user_sid(token: HANDLE) -> io::Result<String> {
    let mut needed: u32 = 0;
    // SAFETY: Size query with a null buffer reports the required byte count in `needed`.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut needed) };
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    // SAFETY: `buf` is `usize`-aligned and at least `needed` bytes long.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetTokenInformation(TokenUser)` wrote a valid `TOKEN_USER` at the buffer start.
    let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    // SAFETY: The token's SID remains live in buf.
    unsafe { sid_string(user.User.Sid) }
}

/// The SID must be valid for the duration of this call.
pub(super) unsafe fn sid_string(sid: windows_sys::Win32::Security::PSID) -> io::Result<String> {
    let mut wide: *mut u16 = std::ptr::null_mut();
    // SAFETY: The caller retains the owning Windows buffer.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut wide) } == 0 || wide.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `wide` is valid for `len` UTF-16 units.
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
    // SAFETY: `wide` was allocated by `ConvertSidToStringSidW` and must be released via `LocalFree`.
    unsafe { LocalFree(wide.cast::<c_void>() as HLOCAL) };
    Ok(sid)
}

/// Returns the string SID of the current process user (for example `S-1-5-21-...-1001`).
pub(crate) fn current_user_sid() -> io::Result<String> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that needs no closing.
    let token = open_process_token(unsafe { GetCurrentProcess() })?;
    token_user_sid(token.0)
}

/// Returns the Terminal Services session id of the current process.
pub(crate) fn current_session_id() -> io::Result<u32> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that needs no closing.
    let token = open_process_token(unsafe { GetCurrentProcess() })?;
    let mut session: u32 = 0;
    let mut returned: u32 = 0;
    // SAFETY: `session` is a valid `u32` output buffer for `TokenSessionId`.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenSessionId,
            (&raw mut session).cast(),
            u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
            &raw mut returned,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

/// Returns the PID currently registered by the Service Control Manager for `service_name`.
fn running_service_pid(service_name: &str) -> io::Result<u32> {
    // SAFETY: Null machine/database names select the local active SCM database.
    let scm =
        ScHandle(unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) });
    if scm.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let wide: Vec<u16> = OsStr::new(service_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated UTF-16; `SERVICE_QUERY_STATUS` is granted to all users.
    let service = ScHandle(unsafe { OpenServiceW(scm.0, wide.as_ptr(), SERVICE_QUERY_STATUS) });
    if service.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `SERVICE_STATUS_PROCESS` is plain-old-data.
    let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
    let mut needed: u32 = 0;
    // SAFETY: `status` is a valid output buffer of the declared size.
    let ok = unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            u32::try_from(std::mem::size_of::<SERVICE_STATUS_PROCESS>()).unwrap_or(u32::MAX),
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(status.dwProcessId)
}

/// Verifies that the server end of a connected Named Pipe client handle is trustworthy: either the
/// process the SCM reports for `service_name`, or a process running as the current user (an
/// unprivileged development daemon, which cannot escalate anything).
///
/// Defends against pipe squatting when the privileged service is stopped.
pub(crate) fn verify_pipe_server(pipe: RawHandle, service_name: &str) -> io::Result<()> {
    let mut server_pid: u32 = 0;
    // SAFETY: `pipe` is a live connected Named Pipe client handle.
    if unsafe { GetNamedPipeServerProcessId(pipe as HANDLE, &raw mut server_pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if server_pid != 0 && running_service_pid(service_name).is_ok_and(|pid| pid == server_pid) {
        return Ok(());
    }

    // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` opens a read-only process handle.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server_pid) };
    if !process.is_null() {
        let process = OwnedHandle(process);
        if let Ok(token) = open_process_token(process.0)
            && let (Ok(server_sid), Ok(own_sid)) = (token_user_sid(token.0), current_user_sid())
            && server_sid.eq_ignore_ascii_case(&own_sid)
        {
            return Ok(());
        }
    }

    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "named pipe server (pid {server_pid}) is neither the registered '{service_name}' service nor owned by the current user"
        ),
    ))
}

/// Returns the elapsed system uptime since boot via `GetTickCount64`.
pub(crate) fn windows_system_uptime() -> Duration {
    // SAFETY: `GetTickCount64` takes no pointers and cannot fail.
    Duration::from_millis(unsafe { GetTickCount64() })
}

/// Queries the read-only SCM status (and start type when permitted) of `service_name`.
pub(crate) fn query_windows_service_state(
    service_name: &str,
) -> io::Result<WindowsServiceScmState> {
    // SAFETY: Null machine/database names select the local active SCM database.
    let scm =
        ScHandle(unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) });
    if scm.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let wide: Vec<u16> = OsStr::new(service_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut has_query_config = true;
    // SAFETY: `wide` is NUL-terminated UTF-16; standard users have read-only query rights.
    let mut service = ScHandle(unsafe {
        OpenServiceW(
            scm.0,
            wide.as_ptr(),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        )
    });
    if service.0.is_null() {
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            return Ok(WindowsServiceScmState::NotInstalled);
        }
        if raw == Some(ERROR_ACCESS_DENIED as i32) {
            has_query_config = false;
            // SAFETY: Fall back to `SERVICE_QUERY_STATUS` only if `SERVICE_QUERY_CONFIG` is denied.
            service = ScHandle(unsafe { OpenServiceW(scm.0, wide.as_ptr(), SERVICE_QUERY_STATUS) });
            if service.0.is_null() {
                let fallback_err = io::Error::last_os_error();
                if fallback_err.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
                    return Ok(WindowsServiceScmState::NotInstalled);
                }
                return Err(fallback_err);
            }
        } else {
            return Err(err);
        }
    }

    // SAFETY: `SERVICE_STATUS_PROCESS` is plain-old-data.
    let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
    let mut needed: u32 = 0;
    // SAFETY: `status` is a valid output buffer of the declared size.
    let ok = unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            u32::try_from(std::mem::size_of::<SERVICE_STATUS_PROCESS>()).unwrap_or(u32::MAX),
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    let start_type = if has_query_config {
        query_service_start_type(service.0)
    } else {
        None
    };

    Ok(classify_windows_service_state(
        status.dwCurrentState,
        start_type,
    ))
}

fn query_service_start_type(
    service: windows_sys::Win32::System::Services::SC_HANDLE,
) -> Option<u32> {
    let mut needed: u32 = 0;
    // SAFETY: Size probe with null buffer populates `needed` when returning `ERROR_INSUFFICIENT_BUFFER`.
    let first = unsafe { QueryServiceConfigW(service, std::ptr::null_mut(), 0, &raw mut needed) };
    if first == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
            return None;
        }
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buf = vec![0usize; words];
    let buf_bytes = u32::try_from(buf.len().saturating_mul(std::mem::size_of::<usize>())).ok()?;
    // SAFETY: `buf` is `usize`-aligned and at least `needed` bytes long.
    let ok = unsafe {
        QueryServiceConfigW(
            service,
            buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>(),
            buf_bytes,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `QueryServiceConfigW` wrote a valid `QUERY_SERVICE_CONFIGW` at the start of `buf`.
    let cfg = unsafe { &*(buf.as_ptr().cast::<QUERY_SERVICE_CONFIGW>()) };
    Some(cfg.dwStartType)
}

fn classify_windows_service_state(
    current_state: u32,
    start_type: Option<u32>,
) -> WindowsServiceScmState {
    match current_state {
        SERVICE_RUNNING => WindowsServiceScmState::Running,
        SERVICE_START_PENDING => WindowsServiceScmState::StartPending,
        SERVICE_STOPPED | SERVICE_STOP_PENDING => {
            if start_type == Some(SERVICE_DISABLED) {
                WindowsServiceScmState::Disabled
            } else {
                WindowsServiceScmState::Stopped {
                    auto_start: start_type == Some(SERVICE_AUTO_START),
                }
            }
        }
        _ => WindowsServiceScmState::Running,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_scm_status_and_start_type_combinations() {
        assert_eq!(
            classify_windows_service_state(SERVICE_RUNNING, Some(SERVICE_AUTO_START)),
            WindowsServiceScmState::Running
        );
        assert_eq!(
            classify_windows_service_state(SERVICE_START_PENDING, Some(SERVICE_AUTO_START)),
            WindowsServiceScmState::StartPending
        );
        assert_eq!(
            classify_windows_service_state(SERVICE_STOPPED, Some(SERVICE_DISABLED)),
            WindowsServiceScmState::Disabled
        );
        assert_eq!(
            classify_windows_service_state(SERVICE_STOPPED, Some(SERVICE_AUTO_START)),
            WindowsServiceScmState::Stopped { auto_start: true }
        );
        assert_eq!(
            classify_windows_service_state(SERVICE_STOPPED, None),
            WindowsServiceScmState::Stopped { auto_start: false }
        );
    }
}
