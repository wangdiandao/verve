//! Linux native shell opener via `xdg-open`.

use std::path::Path;
use std::process::Command;

use crate::SysError;

pub(crate) fn open_path(path: &Path) -> Result<(), SysError> {
    Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to invoke xdg-open: {err}")))?;
    Ok(())
}

pub(crate) fn open_url(url: &str) -> Result<(), SysError> {
    Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to invoke xdg-open: {err}")))?;
    Ok(())
}

pub(crate) fn reveal_in_file_manager(path: &Path) -> Result<(), SysError> {
    let target = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    open_path(target)
}

pub(crate) fn launch_installer(_installer_path: &Path, _args: &[&str]) -> Result<(), SysError> {
    Err(SysError::Unsupported(
        "NSIS installer launch is only supported on Windows",
    ))
}
