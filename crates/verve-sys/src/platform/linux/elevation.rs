//! Linux privilege elevation via `pkexec` and `setcap`/`getcap` TUN capability probing.

use std::path::Path;
use std::process::Command;

use crate::SysError;
use crate::elevation::{ElevatedCommandResult, TunCapabilityStatus};

pub(crate) fn run_elevated(
    program: &Path,
    args: &[&str],
) -> Result<ElevatedCommandResult, SysError> {
    let status = Command::new("pkexec")
        .arg(program)
        .args(args)
        .status()
        .map_err(|err| SysError::Elevation(format!("failed to execute pkexec: {err}")))?;

    let exit_code = status.code().unwrap_or(1);
    if exit_code == 126 {
        return Err(SysError::Elevation(
            "Polkit (pkexec) authentication was dismissed or cancelled by the user".into(),
        ));
    }
    Ok(ElevatedCommandResult { exit_code })
}

pub(crate) fn check_tun_capability(kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    let Some(bin) = kernel_bin else {
        return TunCapabilityStatus {
            privileged_service_supported: true,
            has_setcap_net_admin: false,
            detail: "Linux TUN supports systemd verve-service or `setcap cap_net_admin,cap_net_bind_service=+ep <mihomo>`".into(),
        };
    };

    let output = Command::new("getcap").arg(bin).output();
    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            let has_net_admin = stdout.contains("cap_net_admin");
            let detail = if has_net_admin {
                format!(
                    "kernel binary `{}` has Linux capabilities: {}",
                    bin.display(),
                    stdout.trim()
                )
            } else {
                format!(
                    "kernel binary `{}` lacks cap_net_admin; install systemd verve-service or run `sudo setcap cap_net_admin,cap_net_bind_service=+ep {}`",
                    bin.display(),
                    bin.display()
                )
            };
            TunCapabilityStatus {
                privileged_service_supported: true,
                has_setcap_net_admin: has_net_admin,
                detail,
            }
        }
        _ => TunCapabilityStatus {
            privileged_service_supported: true,
            has_setcap_net_admin: false,
            detail: format!(
                "unable to query file capabilities for `{}` via getcap; use systemd verve-service or setcap",
                bin.display()
            ),
        },
    }
}
