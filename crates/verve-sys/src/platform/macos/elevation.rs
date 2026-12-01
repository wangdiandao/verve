//! macOS administrator elevation via `/usr/bin/osascript`.

use std::path::Path;
use std::process::Command;

use crate::SysError;
use crate::elevation::{ElevatedCommandResult, TunCapabilityStatus, quote_posix_arg};

pub(crate) fn run_elevated(
    program: &Path,
    args: &[&str],
) -> Result<ElevatedCommandResult, SysError> {
    let mut shell_parts = Vec::with_capacity(args.len() + 1);
    shell_parts.push(quote_posix_arg(&program.to_string_lossy()));
    for arg in args {
        shell_parts.push(quote_posix_arg(arg));
    }
    let shell_cmd = shell_parts.join(" ");
    let escaped_applescript = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{escaped_applescript}\" with administrator privileges");

    let output = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|err| SysError::Elevation(format!("failed to execute osascript: {err}")))?;

    let exit_code = output.status.code().unwrap_or(1);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.contains("User canceled") || stderr.contains("-128") {
            return Err(SysError::Elevation(
                "macOS administrator authorization was cancelled by the user".into(),
            ));
        }
    }
    Ok(ElevatedCommandResult { exit_code })
}

pub(crate) fn check_tun_capability(_kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    TunCapabilityStatus {
        privileged_service_supported: true,
        has_setcap_net_admin: false,
        detail: "macOS TUN requires privileged launchd verve-service or administrator privileges"
            .into(),
    }
}
