//! Safe Windows shell opening using Win32 `ShellExecuteW` (never `cmd.exe`).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::SysError;

fn to_wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn shell_execute_open(target: &OsStr) -> Result<(), SysError> {
    let verb = to_wide_null(OsStr::new("open"));
    let file = to_wide_null(target);

    // SAFETY: `verb` and `file` are valid NUL-terminated UTF-16 strings; `ShellExecuteW`
    // returns an HINSTANCE > 32 on success or an error code <= 32 on failure.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code <= 32 {
        return Err(SysError::ShellOpen(format!(
            "ShellExecuteW failed with code {code} for `{}`",
            target.to_string_lossy()
        )));
    }
    Ok(())
}

pub(crate) fn open_path(path: &Path) -> Result<(), SysError> {
    shell_execute_open(path.as_os_str())
}

pub(crate) fn open_url(url: &str) -> Result<(), SysError> {
    shell_execute_open(OsStr::new(url))
}

pub(crate) fn reveal_in_file_manager(path: &Path) -> Result<(), SysError> {
    use std::os::windows::process::CommandExt;

    if path.is_dir() {
        return shell_execute_open(path.as_os_str());
    }

    if path.to_string_lossy().contains('"') {
        return Err(SysError::ShellOpen(
            "cannot reveal path containing double quotes".into(),
        ));
    }

    // Quote `<path>` using `raw_arg` so paths containing commas (e.g. `Doe, John\file.yaml`)
    // are not split by Explorer's `/select,` parser and quotes are not double-escaped.
    let mut raw_select = std::ffi::OsString::from("/select,\"");
    raw_select.push(path.as_os_str());
    raw_select.push("\"");
    Command::new("explorer.exe")
        .raw_arg(raw_select)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to spawn explorer.exe: {err}")))?;
    Ok(())
}

pub(crate) fn launch_installer(installer_path: &Path, args: &[&str]) -> Result<(), SysError> {
    let verb = to_wide_null(OsStr::new("open"));
    let file = to_wide_null(installer_path.as_os_str());
    let joined_params = args
        .iter()
        .map(|arg| crate::elevation::quote_windows_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let params = to_wide_null(OsStr::new(&joined_params));
    let work_dir = installer_path
        .parent()
        .map(|dir| to_wide_null(dir.as_os_str()));

    // SAFETY: All wide string buffers are valid NUL-terminated UTF-16 slices alive for the call.
    // `ShellExecuteW` returns an HINSTANCE > 32 on success or an error code <= 32 on failure.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            if joined_params.is_empty() {
                std::ptr::null()
            } else {
                params.as_ptr()
            },
            work_dir.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code <= 32 {
        return Err(SysError::ShellOpen(format!(
            "ShellExecuteW failed with code {code} while launching installer `{}`",
            installer_path.display()
        )));
    }
    Ok(())
}
