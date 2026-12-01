//! Windows UAC privilege elevation via `ShellExecuteExW("runas")` with wait & exit-code capture.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NO_CONSOLE, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::SysError;
use crate::elevation::{ElevatedCommandResult, TunCapabilityStatus, quote_windows_arg};

fn to_wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

pub(crate) fn run_elevated(
    program: &Path,
    args: &[&str],
) -> Result<ElevatedCommandResult, SysError> {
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
                "UAC elevation prompt was cancelled by the user".into(),
            ));
        }
        return Err(SysError::Elevation(format!(
            "ShellExecuteExW(runas) failed (Win32 error {code}): {}",
            std::io::Error::from_raw_os_error(code as i32)
        )));
    }

    if sei.hProcess.is_null() {
        return Err(SysError::Elevation(
            "ShellExecuteExW succeeded but did not return a child process handle".into(),
        ));
    }

    struct ProcessHandleGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for ProcessHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned process handle returned by `ShellExecuteExW`.
                unsafe { CloseHandle(self.0) };
            }
        }
    }
    let handle = ProcessHandleGuard(sei.hProcess);

    // SAFETY: Waiting on a valid process handle owned by `handle`.
    let wait_status = unsafe { WaitForSingleObject(handle.0, INFINITE) };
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
    TunCapabilityStatus {
        privileged_service_supported: true,
        has_setcap_net_admin: false,
        detail: "Windows TUN requires privileged verve-service (installed via UAC) or Administrator privileges".into(),
    }
}
