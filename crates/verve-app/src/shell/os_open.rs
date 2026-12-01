//! Safe cross-platform OS shell launcher for opening local files, folders, and HTTPS URLs.
//!
//! Avoids invoking `cmd.exe` on Windows (which is vulnerable to shell metacharacter injection)
//! by delegating directly to Win32 `ShellExecuteW`.

use std::path::Path;

/// Opens a local filesystem path or `http(s)://` URL using the host operating system's default handler.
pub(crate) fn open_path_or_url(target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("target path or URL is empty".to_owned());
    }

    // Reject dangerous URI schemes while allowing local filesystem paths and http(s) URLs.
    if let Some((scheme, _)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower != "http" && lower != "https" {
            return Err(format!("unsupported URL scheme: {scheme}"));
        }
    }

    #[cfg(target_os = "windows")]
    {
        open_windows_shell_execute(trimmed)
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// Opens a local file or directory path in the OS default editor/file manager.
pub(crate) fn open_path(path: &Path) -> Result<(), String> {
    open_path_or_url(&path.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn open_windows_shell_execute(target: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let operation = to_wide_null("open");
    let file = to_wide_null(target);

    // SAFETY: `operation` and `file` are valid NUL-terminated UTF-16 buffers that outlive
    // the synchronous `ShellExecuteW` call; all optional pointers are null.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };

    // Per Win32 documentation, return values > 32 indicate success.
    if (result as isize) > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW failed with status code {}",
            result as isize
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_non_http_schemes() {
        assert!(open_path_or_url("").is_err());
        assert!(open_path_or_url("   ").is_err());
        assert!(open_path_or_url("javascript://alert(1)").is_err());
        assert!(open_path_or_url("file:///etc/passwd").is_err());
    }
}
