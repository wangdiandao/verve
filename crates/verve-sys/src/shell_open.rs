//! Safe OS file, URL, and file-manager opener without spawning `cmd.exe`.

use std::path::Path;

use crate::SysError;

/// Platform abstraction for opening local files, web URLs, and revealing paths in the OS file manager.
pub trait ShellOpener: Send + Sync {
    /// Opens a local file or directory with the OS default application.
    fn open_path(&self, path: &Path) -> Result<(), SysError>;

    /// Opens an external web URL (`http://`, `https://`, or `mailto:`) in the OS default handler.
    fn open_url(&self, url: &str) -> Result<(), SysError>;

    /// Reveals `path` inside the OS file manager (Explorer, Finder, or default desktop file manager).
    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), SysError>;
}

/// Production [`ShellOpener`] backed by native OS APIs (`ShellExecuteW`, `open`, `xdg-open`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsShellOpener;

impl ShellOpener for OsShellOpener {
    fn open_path(&self, path: &Path) -> Result<(), SysError> {
        open_path(path)
    }

    fn open_url(&self, url: &str) -> Result<(), SysError> {
        open_url(url)
    }

    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), SysError> {
        reveal_in_file_manager(path)
    }
}

/// Validates a local path before passing it to an OS shell opener.
pub(crate) fn validate_local_path(path: &Path) -> Result<(), SysError> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Err(SysError::ShellOpen("target path must not be empty".into()));
    }
    if raw.chars().any(char::is_control) {
        return Err(SysError::ShellOpen(
            "target path must not contain control characters".into(),
        ));
    }
    Ok(())
}

/// Validates that `url` uses an allowed safe external scheme (`http://`, `https://`, or `mailto:`)
/// and contains no control characters or whitespace.
pub(crate) fn validate_safe_url(url: &str) -> Result<&str, SysError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(SysError::ShellOpen("target URL must not be empty".into()));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(SysError::ShellOpen(
            "target URL must not contain whitespace or control characters".into(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    let allowed = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:");
    if !allowed {
        return Err(SysError::ShellOpen(format!(
            "unsupported URL scheme in `{trimmed}` (only http://, https://, and mailto: are permitted)"
        )));
    }

    Ok(trimmed)
}

/// Opens a local file or directory using the platform's native handler (never `cmd.exe`).
pub fn open_path(path: &Path) -> Result<(), SysError> {
    validate_local_path(path)?;
    crate::platform::shell_open::open_path(path)
}

/// Opens a validated external URL (`http://`, `https://`, or `mailto:`) in the OS default browser.
pub fn open_url(url: &str) -> Result<(), SysError> {
    let clean = validate_safe_url(url)?;
    crate::platform::shell_open::open_url(clean)
}

/// Reveals `path` in the OS file manager (selecting the file when supported).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), SysError> {
    validate_local_path(path)?;
    crate::platform::shell_open::reveal_in_file_manager(path)
}

/// Launches a downloaded native installer executable detached with optional arguments.
///
/// On Windows this invokes `ShellExecuteW("open", ...)` so NSIS installers with
/// `RequestExecutionLevel admin` trigger standard UAC elevation cleanly without `cmd.exe`.
pub fn launch_installer(installer_path: &Path, args: &[&str]) -> Result<(), SysError> {
    validate_local_path(installer_path)?;
    if !installer_path.is_file() {
        return Err(SysError::ShellOpen(format!(
            "installer path `{}` does not exist or is not a file",
            installer_path.display()
        )));
    }
    for arg in args {
        if arg.chars().any(char::is_control) {
            return Err(SysError::ShellOpen(
                "installer argument must not contain control characters".into(),
            ));
        }
    }
    crate::platform::shell_open::launch_installer(installer_path, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_safe_url_allows_http_https_mailto_and_blocks_dangerous_schemes() {
        assert_eq!(
            validate_safe_url("  https://github.com/wangdiandao/verve?a=1&b=2  ").unwrap(),
            "https://github.com/wangdiandao/verve?a=1&b=2"
        );
        assert_eq!(
            validate_safe_url("http://127.0.0.1:9090/ui").unwrap(),
            "http://127.0.0.1:9090/ui"
        );
        assert_eq!(
            validate_safe_url("mailto:support@example.com").unwrap(),
            "mailto:support@example.com"
        );

        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/calc.exe",
            "cmd://foo",
            "https://example.com/a b",
            "https://example.com/\nfoo",
        ] {
            assert!(
                validate_safe_url(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn validate_local_path_rejects_empty_and_control_chars() {
        assert!(validate_local_path(Path::new("")).is_err());
        assert!(validate_local_path(Path::new("   ")).is_err());
        assert!(validate_local_path(Path::new("foo\0bar")).is_err());
        assert!(validate_local_path(Path::new("foo\nbar")).is_err());
        assert!(validate_local_path(Path::new("C:\\Users\\demo\\a&b.yaml")).is_ok());
    }
}
