//! macOS native shell opener via `/usr/bin/open`.

use std::path::Path;
use std::process::Command;

use crate::SysError;

pub(crate) fn open_path(path: &Path) -> Result<(), SysError> {
    Command::new("/usr/bin/open")
        .arg(path)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to invoke /usr/bin/open: {err}")))?;
    Ok(())
}

pub(crate) fn open_url(url: &str) -> Result<(), SysError> {
    Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to invoke /usr/bin/open: {err}")))?;
    Ok(())
}

pub(crate) fn reveal_in_file_manager(path: &Path) -> Result<(), SysError> {
    Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map_err(|err| SysError::ShellOpen(format!("failed to invoke /usr/bin/open -R: {err}")))?;
    Ok(())
}

pub(crate) fn launch_installer(_installer_path: &Path, _args: &[&str]) -> Result<(), SysError> {
    Err(SysError::Unsupported(
        "NSIS installer launch is only supported on Windows",
    ))
}
