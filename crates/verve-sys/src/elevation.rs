//! OS privilege elevation (`runas` / `osascript` / `pkexec`) and TUN capability probing.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::SysError;

/// Default maximum time to wait for an elevated maintenance command before timing out.
pub const DEFAULT_ELEVATED_TIMEOUT: Duration = Duration::from_secs(120);

/// Default number of trailing non-empty lines extracted from an elevated command's diagnostic log.
pub const DEFAULT_DIAGNOSTIC_TAIL_LINES: usize = 20;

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

/// Options controlling timeout and failure diagnostics for elevated process execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedRunOptions {
    /// Maximum time to wait for the elevated child process to exit (`None` disables the timeout).
    ///
    /// Defaults to `Some(DEFAULT_ELEVATED_TIMEOUT)` (120 seconds) to prevent infinite hangs.
    pub timeout: Option<Duration>,
    /// Optional path to a log file written by the elevated child process.
    ///
    /// When the elevated process times out or exits with a non-zero exit code, trailing lines
    /// written to this file are attached to the returned [`SysError::Elevation`] message.
    pub diagnostic_log_path: Option<PathBuf>,
    /// Maximum number of trailing lines to read from `diagnostic_log_path` on failure.
    pub diagnostic_tail_lines: usize,
}

impl Default for ElevatedRunOptions {
    fn default() -> Self {
        Self {
            timeout: Some(DEFAULT_ELEVATED_TIMEOUT),
            diagnostic_log_path: None,
            diagnostic_tail_lines: DEFAULT_DIAGNOSTIC_TAIL_LINES,
        }
    }
}

impl ElevatedRunOptions {
    /// Overrides the maximum wait timeout for the elevated command.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Attaches a diagnostic log file whose trailing lines are included on failure or timeout.
    pub fn with_diagnostic_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.diagnostic_log_path = Some(path.into());
        self
    }

    /// Sets the maximum number of trailing lines read from the diagnostic log on failure.
    pub fn with_diagnostic_tail_lines(mut self, max_lines: usize) -> Self {
        self.diagnostic_tail_lines = max_lines.max(1);
        self
    }
}

/// Summary of host TUN privilege capabilities (privileged daemon vs Linux file capabilities).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunCapabilityStatus {
    /// Whether the platform supports privileged `verve-service` installation for TUN mode.
    pub privileged_service_supported: bool,
    /// On Linux, whether the inspected kernel binary carries `cap_net_admin` and `cap_net_bind_service`.
    pub has_setcap_net_admin: bool,
    /// Whether the current process itself is already running with elevated OS privileges
    /// (Windows Administrator token, or Unix `euid == 0`).
    #[serde(default)]
    pub is_elevated: bool,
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

    /// Executes `program` with `args` under elevated OS privileges with timeout and optional
    /// diagnostic log capture on failure.
    ///
    /// Unlike [`Self::run_elevated`], returns `Err(SysError::Elevation(...))` when the elevated
    /// child exits with a non-zero exit code, embedding any trailing diagnostic log output.
    fn run_elevated_with_options(
        &self,
        program: &Path,
        args: &[&str],
        options: &ElevatedRunOptions,
    ) -> Result<ElevatedCommandResult, SysError> {
        let initial_offset = options
            .diagnostic_log_path
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok().map(|m| m.len()));
        let result = self.run_elevated(program, args)?;
        if result.success() {
            Ok(result)
        } else {
            Err(SysError::Elevation(format_elevated_failure(
                program,
                result.exit_code,
                options.diagnostic_log_path.as_deref(),
                initial_offset,
                options.diagnostic_tail_lines,
            )))
        }
    }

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

    fn run_elevated_with_options(
        &self,
        program: &Path,
        args: &[&str],
        options: &ElevatedRunOptions,
    ) -> Result<ElevatedCommandResult, SysError> {
        run_elevated_with_options(program, args, options)
    }

    fn check_tun_capability(&self, kernel_bin: Option<&Path>) -> TunCapabilityStatus {
        check_tun_capability(kernel_bin)
    }
}

/// Returns `true` when the current process is already running with elevated OS privileges
/// (Windows elevated Administrator token, or Unix `geteuid() == 0`).
pub fn is_process_elevated() -> bool {
    crate::platform::elevation::is_process_elevated()
}

/// Executes `program` with `args` under elevated OS privileges and waits for its exit code
/// (bounded by [`DEFAULT_ELEVATED_TIMEOUT`]).
///
/// Validates that `program` exists before triggering an OS elevation prompt. Returns
/// `Ok(ElevatedCommandResult)` even on non-zero exit codes for backward compatibility; use
/// [`run_elevated_with_options`] when you want non-zero exits converted into rich diagnostic errors.
pub fn run_elevated(program: &Path, args: &[&str]) -> Result<ElevatedCommandResult, SysError> {
    validate_elevated_invocation(program, args)?;
    let options = ElevatedRunOptions::default();
    crate::platform::elevation::run_elevated(program, args, &options)
}

/// Executes `program` with `args` under elevated OS privileges using explicit timeout and
/// diagnostic log options.
///
/// Validates that `program` exists before triggering an OS elevation prompt. Distinguishes user
/// UAC/Polkit/osascript cancellation cleanly, guards against infinite hangs via `options.timeout`,
/// and returns a rich [`SysError::Elevation`] including trailing lines from
/// `options.diagnostic_log_path` whenever the elevated process times out or exits non-zero.
pub fn run_elevated_with_options(
    program: &Path,
    args: &[&str],
    options: &ElevatedRunOptions,
) -> Result<ElevatedCommandResult, SysError> {
    validate_elevated_invocation(program, args)?;
    let initial_offset = options
        .diagnostic_log_path
        .as_deref()
        .and_then(|path| std::fs::metadata(path).ok().map(|m| m.len()));
    let result = crate::platform::elevation::run_elevated(program, args, options)?;
    if result.success() {
        Ok(result)
    } else {
        Err(SysError::Elevation(format_elevated_failure(
            program,
            result.exit_code,
            options.diagnostic_log_path.as_deref(),
            initial_offset,
            options.diagnostic_tail_lines,
        )))
    }
}

/// Probes host TUN privilege capabilities (including process elevation status and Linux `getcap`).
pub fn check_tun_capability(kernel_bin: Option<&Path>) -> TunCapabilityStatus {
    crate::platform::elevation::check_tun_capability(kernel_bin)
}

/// Reads up to `max_lines` trailing non-empty lines from a diagnostic log file, capped at 16 KiB.
pub fn read_diagnostic_log_tail(path: &Path, max_lines: usize) -> Option<String> {
    read_diagnostic_log_tail_since(path, None, max_lines)
}

/// Reads trailing lines appended to `path` after `since_offset` (or the tail of the entire file
/// when `since_offset` is `None` or the file was truncated/recreated).
pub(crate) fn read_diagnostic_log_tail_since(
    path: &Path,
    since_offset: Option<u64>,
    max_lines: usize,
) -> Option<String> {
    const MAX_READ_BYTES: u64 = 16 * 1024;
    if max_lines == 0 {
        return None;
    }

    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }

    let start = match since_offset {
        Some(prev) if prev < len => prev.max(len.saturating_sub(MAX_READ_BYTES)),
        Some(prev) if prev == len => return None,
        _ => len.saturating_sub(MAX_READ_BYTES),
    };

    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);

    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }

    let keep_from = lines.len().saturating_sub(max_lines);
    Some(lines[keep_from..].join("\n"))
}

pub(crate) fn format_elevated_failure(
    program: &Path,
    exit_code: i32,
    diagnostic_log: Option<&Path>,
    initial_offset: Option<u64>,
    max_lines: usize,
) -> String {
    let mut message = format!(
        "elevated command `{}` exited with non-zero status code {exit_code}",
        program.display()
    );
    append_diagnostic_log_tail(&mut message, diagnostic_log, initial_offset, max_lines);
    message
}

pub(crate) fn format_elevated_timeout(
    program: &Path,
    timeout_ms: u128,
    diagnostic_log: Option<&Path>,
    initial_offset: Option<u64>,
    max_lines: usize,
) -> String {
    let mut message = format!(
        "elevated command `{}` timed out after {timeout_ms} ms",
        program.display()
    );
    append_diagnostic_log_tail(&mut message, diagnostic_log, initial_offset, max_lines);
    message
}

fn append_diagnostic_log_tail(
    message: &mut String,
    diagnostic_log: Option<&Path>,
    initial_offset: Option<u64>,
    max_lines: usize,
) {
    if let Some(log_path) = diagnostic_log
        && let Some(tail) = read_diagnostic_log_tail_since(log_path, initial_offset, max_lines)
            .or_else(|| read_diagnostic_log_tail(log_path, max_lines))
    {
        message.push_str(&format!(
            "\n--- diagnostic log ({}) ---\n{tail}",
            log_path.display()
        ));
    }
}

/// Validates `program` and `args` before invoking OS privilege elevation APIs.
pub(crate) fn validate_elevated_invocation(program: &Path, args: &[&str]) -> Result<(), SysError> {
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

    validate_program_exists(program)
}

fn validate_program_exists(program: &Path) -> Result<(), SysError> {
    let has_path_component = program.is_absolute() || program.components().count() > 1;
    if has_path_component {
        if !program.exists() {
            return Err(SysError::Elevation(format!(
                "elevated executable does not exist: {}",
                program.display()
            )));
        }
        if !program.is_file() {
            return Err(SysError::Elevation(format!(
                "elevated executable path is not a file: {}",
                program.display()
            )));
        }
        return Ok(());
    }

    if program.is_file() {
        return Ok(());
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        let has_extension = program.extension().is_some();
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return Ok(());
            }
            #[cfg(windows)]
            if !has_extension {
                for ext in ["exe", "cmd", "bat", "com"] {
                    let mut with_ext = candidate.as_os_str().to_os_string();
                    with_ext.push(".");
                    with_ext.push(ext);
                    if Path::new(&with_ext).is_file() {
                        return Ok(());
                    }
                }
            }
        }
        let _ = has_extension;
    }

    Err(SysError::Elevation(format!(
        "elevated executable not found: {}",
        program.display()
    )))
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
    fn run_elevated_rejects_missing_executable_and_directories_before_uac() {
        let missing = std::env::temp_dir().join("verve-definitely-missing-binary-12345.exe");
        let err = run_elevated(&missing, &[]).expect_err("missing path must fail");
        assert!(
            err.to_string().contains("does not exist"),
            "unexpected error: {err}"
        );

        let dir_err = run_elevated(&std::env::temp_dir(), &[]).expect_err("directory must fail");
        assert!(
            dir_err.to_string().contains("not a file"),
            "unexpected error: {dir_err}"
        );

        let missing_bare = run_elevated_with_options(
            Path::new("verve-nonexistent-cmd-98765"),
            &[],
            &ElevatedRunOptions::default(),
        )
        .expect_err("missing bare command must fail");
        assert!(
            missing_bare.to_string().contains("not found"),
            "unexpected error: {missing_bare}"
        );
    }

    #[test]
    fn read_diagnostic_log_tail_returns_trailing_non_empty_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("service-install.log");
        std::fs::write(&log_path, "line 1\n\nline 2\nline 3\n   \nline 4\n").expect("write log");

        let tail = read_diagnostic_log_tail(&log_path, 2).expect("tail lines");
        assert_eq!(tail, "line 3\nline 4");

        let formatted =
            format_elevated_failure(Path::new("verve-service.exe"), 5, Some(&log_path), None, 2);
        assert!(formatted.contains("status code 5"));
        assert!(formatted.contains("line 3\nline 4"));

        let timed_out = format_elevated_timeout(
            Path::new("verve-service.exe"),
            5_000,
            Some(&log_path),
            None,
            2,
        );
        assert!(timed_out.contains("timed out after 5000 ms"));
        assert!(timed_out.contains("line 3\nline 4"));
    }

    #[test]
    fn check_tun_capability_returns_valid_status() {
        let status = check_tun_capability(None);
        assert!(status.privileged_service_supported);
        assert_eq!(status.is_elevated, is_process_elevated());
        assert!(!status.detail.is_empty());
    }
}
