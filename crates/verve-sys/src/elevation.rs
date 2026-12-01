//! OS privilege elevation (`runas` / `osascript` / `pkexec`) and TUN capability probing.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::SysError;

/// Exit result returned by an elevated command invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevatedCommandResult {
    /// OS process exit status code (`0` indicates success).
    pub exit_code: i32,
}

impl ElevatedCommandResult {
    /// Returns `true` when the elevated command exited with status code `0`.
    pub const fn success(self) -> bool {
        self.exit_code == 0
    }
}

/// Summary of host TUN privilege capabilities (privileged daemon vs Linux file capabilities).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunCapabilityStatus {
    /// Whether the platform supports privileged `verve-service` installation for TUN mode.
    pub privileged_service_supported: bool,
    /// On Linux, whether the inspected kernel binary carries `cap_net_admin` and `cap_net_bind_service`.
    pub has_setcap_net_admin: bool,
    /// Human-readable diagnostic summary of the probe result.
    pub detail: String,
}

/// Platform abstraction for running privileged maintenance commands (such as installing or
/// uninstalling `verve-service`) and probing TUN capability status.
pub trait PrivilegeElevator: Send + Sync {
    /// Executes `program` with `args` under elevated OS privileges and waits for completion.
    fn run_elevated(
        &self,
        program: &Path,
        args: &[&str],
    ) -> Result<ElevatedCommandResult, SysError>;

    /// Probes host TUN privilege readiness for `kernel_bin` (if known).
    fn check_tun_capability(&self, kernel_bin: Option<&Path>) -> TunCapabilityStatus;
}

/// Production [`PrivilegeElevator`] backed by Windows `ShellExecuteExW("runas")`,
/// macOS `osascript`, or Linux `pkexec` + `getcap`.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsPrivilegeElevator;

impl PrivilegeElevator for OsPrivilegeElevator {
    fn run_elevated(
        &self,
        program: &Path,
        args: &[&str],
    ) -> Result<ElevatedCommandResult, SysError> {
        run_elevated(program, args)
    }

    fn check_tun_capability(&self, kernel_bin: Option<&Path>) -> TunCapabilityStatus {
        check_tun_capability(kernel_bin)
    }
}

/// Executes `program` with `args` under elevated OS privileges and waits for its exit code.
pub fn run_elevated(program: &Path, args: &[&str]) -> Result<ElevatedCommandResult, SysError> {
    if program.as_os_str().is_empty() {
        return Err(SysError::Elevation(
            "elevated program path must not be empty".into(),
        ));
    }
    if program.to_string_lossy().contains('\0') || args.iter().any(|arg| arg.contains('\0')) {
        return Err(SysError::Elevation(
            "elevated command arguments must not contain NUL bytes".into(),
        ));
    }
    crate::platform::elevation::run_elevated(program, args)
}

/// Probes host TUN privilege capabilities (for example Linux `getcap` on `kernel_bin`).
pub fn check_tun_capability(kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    crate::platform::elevation::check_tun_capability(kernel_bin)
}

/// Escapes a single argument according to Windows `CommandLineToArgvW` rules.
#[cfg(any(windows, test))]
pub(crate) fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Escapes a single argument for POSIX shells using single quotes.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn quote_posix_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_posix_argument_quoting_handles_spaces_quotes_and_slashes() {
        assert_eq!(quote_windows_arg("--install"), "--install");
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\Verve\"),
            r#""C:\Program Files\Verve\\""#
        );
        assert_eq!(quote_windows_arg(r#"a "b" c"#), r#""a \"b\" c""#);
        assert_eq!(quote_windows_arg(""), r#""""#);

        assert_eq!(
            quote_posix_arg("/usr/local/bin/mihomo"),
            "'/usr/local/bin/mihomo'"
        );
        assert_eq!(quote_posix_arg("it's a test"), "'it'\"'\"'s a test'");
        assert_eq!(quote_posix_arg(""), "''");
    }

    #[test]
    fn run_elevated_rejects_empty_program_and_nul_args() {
        assert!(run_elevated(Path::new(""), &[]).is_err());
        assert!(run_elevated(Path::new("verve-service"), &["--bad\0arg"]).is_err());
    }

    #[test]
    fn check_tun_capability_returns_valid_status() {
        let status = check_tun_capability(None);
        assert!(status.privileged_service_supported);
        assert!(!status.detail.is_empty());
    }
}
