//! Linux privilege elevation via `pkexec` and `setcap`/`getcap` TUN capability probing.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::SysError;
use crate::elevation::{
    ElevatedCommandResult, ElevatedRunOptions, TunCapabilityStatus, format_elevated_timeout,
};

pub(crate) fn is_process_elevated() -> bool {
    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    unsafe { libc::geteuid() == 0 }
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

    let mut child = Command::new("pkexec")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| SysError::Elevation(format!("failed to execute pkexec: {err}")))?;

    let status = if let Some(timeout) = options.timeout {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(SysError::Elevation(format_elevated_timeout(
                            program,
                            timeout.as_millis(),
                            options.diagnostic_log_path.as_deref(),
                            initial_log_offset,
                            options.diagnostic_tail_lines,
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => return Err(SysError::Io(err)),
            }
        }
    } else {
        child
            .wait()
            .map_err(|err| SysError::Elevation(format!("failed to wait on pkexec: {err}")))?
    };

    let exit_code = status.code().unwrap_or(1);
    if exit_code == 126 {
        return Err(SysError::Elevation(
            "Polkit (pkexec) authentication was dismissed or cancelled by the user".into(),
        ));
    }
    Ok(ElevatedCommandResult { exit_code })
}

pub(crate) fn check_tun_capability(kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    let elevated = is_process_elevated();
    let Some(bin) = kernel_bin else {
        return TunCapabilityStatus {
            privileged_service_supported: true,
            has_setcap_net_admin: false,
            is_elevated: elevated,
            detail: "Linux TUN supports systemd verve-service or `setcap cap_net_admin,cap_net_bind_service=+ep <mihomo>`".into(),
        };
    };

    let output = ["getcap", "/usr/sbin/getcap", "/sbin/getcap"]
        .into_iter()
        .find_map(|tool| Command::new(tool).arg(bin).output().ok());
    match output {
        Some(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            let has_net_admin = stdout.contains("cap_net_admin");
            let has_net_bind = stdout.contains("cap_net_bind_service");
            let has_all = has_net_admin && has_net_bind;
            let detail = if has_all {
                format!(
                    "kernel binary `{}` has Linux capabilities: {}",
                    bin.display(),
                    stdout.trim()
                )
            } else {
                format!(
                    "kernel binary `{}` lacks required capabilities (cap_net_admin={}, cap_net_bind_service={}); install systemd verve-service or run `sudo setcap cap_net_admin,cap_net_bind_service=+ep {}`",
                    bin.display(),
                    has_net_admin,
                    has_net_bind,
                    bin.display()
                )
            };
            TunCapabilityStatus {
                privileged_service_supported: true,
                has_setcap_net_admin: has_all,
                is_elevated: elevated,
                detail,
            }
        }
        _ => TunCapabilityStatus {
            privileged_service_supported: true,
            has_setcap_net_admin: false,
            is_elevated: elevated,
            detail: format!(
                "unable to query file capabilities for `{}` via getcap (/usr/sbin/getcap, /sbin/getcap); use systemd verve-service or setcap",
                bin.display()
            ),
        },
    }
}
