//! Windows UAC privilege elevation via `ShellExecuteExW("runas")` with bounded wait,
//! exit-code capture, diagnostic log reporting, and process token elevation probing.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NO_CONSOLE, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::SysError;
use crate::elevation::{
    ElevatedCommandResult, ElevatedRunOptions, TunCapabilityStatus, quote_windows_arg,
    read_diagnostic_log_tail_since,
};

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn to_wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Returns `true` when the current Windows process holds an elevated Administrator token.
pub(crate) fn is_process_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle valid for the current process;
    // `OpenProcessToken` populates `token` on success.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if opened == 0 || token.is_null() {
        return false;
    }
    let _token_guard = HandleGuard(token);

    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned_len: u32 = 0;
    let info_len = u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>())
        .expect("TOKEN_ELEVATION size fits in u32");

    // SAFETY: `token` is a valid queryable token handle and `elevation` is sized for `TokenElevation`.
    let queried = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            info_len,
            &raw mut returned_len,
        )
    };

    queried != 0 && elevation.TokenIsElevated != 0
}

pub(crate) fn run_elevated(
    program: &Path,
    args: &[&str],
    options: &ElevatedRunOptions,
) -> Result<ElevatedCommandResult, SysError> {
    let initial_log_offset = options
        .diagnostic_log_path
        .as_deref()
        .and_then(|path| std::fs::metadata(path).ok().map(|m| m.len()));

    let verb = to_wide_null(OsStr::new("runas"));
    let file = to_wide_null(program.as_os_str());
    let joined_params = args
        .iter()
        .map(|arg| quote_windows_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let params = to_wide_null(OsStr::new(&joined_params));

    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>())
        .expect("SHELLEXECUTEINFOW size fits in u32");
    sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = if joined_params.is_empty() {
        std::ptr::null()
    } else {
        params.as_ptr()
    };
    sei.nShow = SW_HIDE;

    // SAFETY: `sei` and all referenced wide buffers remain valid for the duration of the call.
    let ok = unsafe { ShellExecuteExW(&raw mut sei) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            return Err(SysError::Elevation(
                "UAC elevation prompt was cancelled by the user (ERROR_CANCELLED / 1223)".into(),
            ));
        }
        return Err(SysError::Elevation(format!(
            "ShellExecuteExW(runas) failed for `{}` (Win32 error {code}): {}",
            program.display(),
            std::io::Error::from_raw_os_error(code as i32)
        )));
    }

    if sei.hProcess.is_null() {
        return Err(SysError::Elevation(
            "ShellExecuteExW succeeded but did not return a child process handle".into(),
        ));
    }

    let handle = HandleGuard(sei.hProcess);
    let timeout_ms = match options.timeout {
        Some(dur) => u32::try_from(dur.as_millis())
            .unwrap_or(u32::MAX - 1)
            .min(u32::MAX - 1),
        None => INFINITE,
    };

    // SAFETY: Waiting on a valid process handle owned by `handle`.
    let wait_status = unsafe { WaitForSingleObject(handle.0, timeout_ms) };
    if wait_status == WAIT_TIMEOUT {
        let mut msg = format!(
            "elevated command `{}` timed out after {} ms",
            program.display(),
            timeout_ms
        );
        if let Some(log_path) = options.diagnostic_log_path.as_deref()
            && let Some(tail) = read_diagnostic_log_tail_since(
                log_path,
                initial_log_offset,
                options.diagnostic_tail_lines,
            )
        {
            msg.push_str(&format!(
                "\n--- diagnostic log ({}) ---\n{tail}",
                log_path.display()
            ));
        }
        return Err(SysError::Elevation(msg));
    }
    if wait_status != WAIT_OBJECT_0 {
        return Err(SysError::Elevation(format!(
            "WaitForSingleObject returned unexpected status {wait_status}"
        )));
    }

    let mut exit_code: u32 = 0;
    // SAFETY: `handle.0` is a valid terminated process handle.
    let got_code = unsafe { GetExitCodeProcess(handle.0, &raw mut exit_code) };
    if got_code == 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }

    Ok(ElevatedCommandResult {
        exit_code: exit_code as i32,
    })
}

pub(crate) fn check_tun_capability(_kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    let elevated = is_process_elevated();
    let detail = if elevated {
        "Current process is running with Windows Administrator privileges; TUN mode is available directly or via privileged verve-service"
    } else {
        "Current process is not elevated; Windows TUN requires privileged verve-service (installed via UAC) or Administrator privileges"
    };

    TunCapabilityStatus {
        privileged_service_supported: true,
        has_setcap_net_admin: false,
        is_elevated: elevated,
        detail: detail.into(),
    }
}
