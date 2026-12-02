//! Safe cross-platform OS shell launcher for opening local files, folders, and HTTPS URLs.
//!
//! Delegates directly to [`verve_core::sys`] native OS shell helpers (`ShellExecuteW`, `open`,
//! `xdg-open`), avoiding `cmd.exe` and duplicated platform FFI in the UI crate.

use std::path::Path;

/// Opens a local filesystem path or `http(s)://` / `mailto:` URL using the host OS default handler.
pub(crate) fn open_path_or_url(target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("target path or URL is empty".to_owned());
    }

    if trimmed.contains("://") || trimmed.to_ascii_lowercase().starts_with("mailto:") {
        open_url(trimmed)
    } else {
        open_path(Path::new(trimmed))
    }
}

/// Opens a local file or directory path in the OS default editor/file manager.
pub(crate) fn open_path(path: &Path) -> Result<(), String> {
    verve_core::sys::open_path(path).map_err(|err| err.to_string())
}

/// Opens a validated external URL (`http://`, `https://`, or `mailto:`) in the OS default browser.
pub(crate) fn open_url(url: &str) -> Result<(), String> {
    verve_core::sys::open_url(url).map_err(|err| err.to_string())
}

/// Reveals `path` in the OS file manager (selecting the file when supported).
#[allow(dead_code)]
pub(crate) fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    verve_core::sys::reveal_in_file_manager(path).map_err(|err| err.to_string())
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
        assert!(open_url("ftp://example.com/a").is_err());
    }
}
