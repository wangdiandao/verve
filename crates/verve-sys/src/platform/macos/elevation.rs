//! macOS administrator elevation via `/usr/bin/osascript`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::SysError;
use crate::elevation::{
    ElevatedCommandResult, ElevatedRunOptions, TunCapabilityStatus, format_elevated_timeout,
    quote_posix_arg,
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

    let mut shell_parts = Vec::with_capacity(args.len() + 1);
    shell_parts.push(quote_posix_arg(&program.to_string_lossy()));
    for arg in args {
        shell_parts.push(quote_posix_arg(arg));
    }
    let shell_cmd = shell_parts.join(" ");
    let escaped_applescript = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{escaped_applescript}\" with administrator privileges");

    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| SysError::Elevation(format!("failed to execute osascript: {err}")))?;

    // Drain stderr concurrently on a background thread so a verbose elevated child cannot
    // deadlock on a full OS pipe buffer while we poll `try_wait()` with a timeout.
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let status = if let Some(timeout) = options.timeout {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Some(handle) = stderr_handle {
                            let _ = handle.join();
                        }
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
                Err(err) => {
                    if let Some(handle) = stderr_handle {
                        let _ = handle.join();
                    }
                    return Err(SysError::Io(err));
                }
            }
        }
    } else {
        child
            .wait()
            .map_err(|err| SysError::Elevation(format!("failed to wait on osascript: {err}")))?
    };

    let stderr_bytes = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    let exit_code = status.code().unwrap_or(1);
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        if stderr.contains("User canceled") || stderr.contains("-128") {
            return Err(SysError::Elevation(
                "macOS administrator authorization was cancelled by the user".into(),
            ));
        }
    }
    Ok(ElevatedCommandResult { exit_code })
}

pub(crate) fn check_tun_capability(_kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    let elevated = is_process_elevated();
    TunCapabilityStatus {
        privileged_service_supported: true,
        has_setcap_net_admin: false,
        is_elevated: elevated,
        detail: if elevated {
            "Current process is running as root; macOS TUN is available directly or via launchd verve-service".into()
        } else {
            "macOS TUN requires privileged launchd verve-service or administrator privileges".into()
        },
    }
}
