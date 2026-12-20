//! Windows-specific process supervision, Named Pipe ACLs, native SCM management,
//! firewall integration, orphan verification, and path safety checks.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::RawHandle;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot};
use verve_protocol::{
    IpcRequest, IpcResponse, PROTOCOL_VERSION, WINDOWS_SERVICE_DISPLAY_NAME, WINDOWS_SERVICE_NAME,
};
use windows_service::define_windows_service;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceDependency, ServiceErrorControl, ServiceExitCode, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus,
    ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_dispatcher;
use windows_service::service_manager::{ServiceManager as WinServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANNOT_IMPERSONATE, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE, ERROR_SHARING_VIOLATION,
    ERROR_SUCCESS, FILETIME, HANDLE, HLOCAL, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation, IsWellKnownSid,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, RevertToSelf, SECURITY_ATTRIBUTES,
    TOKEN_ELEVATION, TOKEN_GROUPS, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenGroups,
    TokenIsAppContainer, TokenUser, WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, CTRL_BREAK_EVENT, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, ImpersonateNamedPipeClient};
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, OpenProcess, OpenProcessToken,
    OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};

use crate::allowlist::SecurityPolicy;
use crate::ipc::{ShutdownSignal, read_frame, run_ipc_server_with_ready, write_frame};
use crate::os_service::CliError;
use crate::supervisor::{ServiceSupervisor, to_spawn_path};

/// Windows process creation flag suppressing console window flashes when spawning Mihomo.
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows process creation flag isolating the child in its own console process group so
/// `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid)` can target it without affecting the service.
pub(crate) const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Well-known SID for Windows `LocalSystem` (`NT AUTHORITY\SYSTEM`).
pub(crate) const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
/// Well-known SID for `BUILTIN\Administrators`.
pub(crate) const BUILTIN_ADMINS_SID: &str = "S-1-5-32-544";

/// `SE_GROUP_ENABLED` token group attribute (`winnt.h`).
const SE_GROUP_ENABLED: u32 = 0x0000_0004;
/// `SE_GROUP_USE_FOR_DENY_ONLY` token group attribute (`winnt.h`).
const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x0000_0010;

/// Explicit Named Pipe client access mask granting read/write/attributes/sync WITHOUT
/// `FILE_CREATE_PIPE_INSTANCE` (`0x0004`), so the owner can talk to the pipe but never create
/// (squat) additional instances of it.
pub(crate) const HARDENED_PIPE_CLIENT_ACCESS_HEX: &str = "0x0012019b";

/// SDDL restricting service binary and isolated runtime directories strictly to SYSTEM + Admins.
const PROTECTED_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Windows Defender Firewall rule name managed by `verve-service`.
const WINDOWS_FIREWALL_RULE_NAME: &str = "Verve Privileged Mihomo Inbound";

/// Windows service description displayed in `services.msc`.
const WINDOWS_SERVICE_DESCRIPTION: &str =
    "Privileged proxy kernel supervisor for Verve (TUN and system integration).";

/// Maximum wait time when stopping an existing Windows service during upgrade/uninstall.
const SERVICE_STOP_POLL_TIMEOUT: Duration = Duration::from_secs(20);

/// Time the SCM grants the service at OS shutdown (`SERVICE_CONTROL_PRESHUTDOWN`) to stop the
/// kernel so Mihomo can tear down Wintun routes and restore DNS before the machine powers off.
const SERVICE_PRESHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);

/// Wait hint reported with `StopPending` while the kernel is being stopped.
const SERVICE_STOP_WAIT_HINT: Duration = Duration::from_secs(15);

/// Attempts and delay when recreating a service that is still `ERROR_SERVICE_MARKED_FOR_DELETE`
/// (an uninstall immediately followed by install while other handles are still open).
const SERVICE_CREATE_RETRY_ATTEMPTS: u32 = 20;
const SERVICE_CREATE_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Maximum backoff attempts when Windows Defender / antivirus transiently locks a freshly
/// written file during `replace_file_with_displace`.
const REPLACE_FILE_AV_RETRY_DELAYS_MS: &[u64] = &[100, 125, 150, 175, 200];

/// Retry attempts and delay when `AttachConsole(pid)` transiently fails in Session 0.
const ATTACH_CONSOLE_RETRY_ATTEMPTS: u32 = 3;
const ATTACH_CONSOLE_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Returns `%SystemRoot%\System32\netsh.exe` (falling back to `C:\Windows\System32\netsh.exe`).
fn system_netsh_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("netsh.exe")
}

/// Maximum wait time polling `\\.\pipe\verve-service` readiness after starting the service.
const SERVICE_READY_POLL_TIMEOUT: Duration = Duration::from_secs(15);

fn wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Returns `%ProgramData%\Verve` (falling back to `C:\ProgramData\Verve`).
pub(crate) fn windows_program_data_verve_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Verve")
}

/// Default isolated runtime directory for `verve-service` on Windows.
pub(crate) fn default_service_runtime_dir() -> PathBuf {
    if is_running_as_system_or_elevated() {
        windows_program_data_verve_dir().join("service-runtime")
    } else {
        std::env::temp_dir().join(format!("verve-service-runtime-{}", std::process::id()))
    }
}

/// Default persistent log file path for `verve-service` on Windows.
pub(crate) fn default_service_log_path() -> PathBuf {
    windows_program_data_verve_dir()
        .join("logs")
        .join("verve-service.log")
}

fn is_running_as_system_or_elevated() -> bool {
    if current_process_user_sid()
        .map(|sid| sid == LOCAL_SYSTEM_SID)
        .unwrap_or(false)
    {
        return true;
    }

    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: Querying our own process token with read-only `TOKEN_QUERY`.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut raw_token) };
    if opened == 0 || raw_token.is_null() {
        return false;
    }
    let token = OwnedHandle(raw_token);
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned: u32 = 0;
    // SAFETY: `elevation` matches `TokenElevation` output layout.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&raw mut elevation).cast::<c_void>(),
            u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>()).unwrap_or(4),
            &raw mut returned,
        )
    };
    ok != 0 && elevation.TokenIsElevated != 0
}

/// Returns `true` if `path` is a symbolic link, junction, or other Windows reparse point.
pub(crate) fn is_reparse_or_symlink(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        }
        Err(_) => false,
    }
}

/// Returns `true` if `path` equals or is nested beneath `%ProgramData%\Verve`.
pub(crate) fn is_under_program_data_verve(path: &Path) -> bool {
    let base = normalize_windows_path(&windows_program_data_verve_dir());
    let norm = normalize_windows_path(path);
    norm == base || norm.starts_with(&format!("{base}\\"))
}

/// Collects every path segment that must be verified free of reparse points / junctions.
///
/// For paths under `%ProgramData%\Verve`, returns every segment from `%ProgramData%\Verve` down
/// to `dir` (inclusive). For arbitrary paths outside `%ProgramData%\Verve`, returns every existing
/// ancestor strictly below the volume root / `%TEMP%` plus `dir` itself.
fn collect_checked_dir_segments(dir: &Path) -> Vec<PathBuf> {
    let mut segments = Vec::new();
    let program_data_verve = windows_program_data_verve_dir();
    if is_under_program_data_verve(dir) {
        let base_norm = normalize_windows_path(&program_data_verve);
        let mut cur = Some(dir);
        while let Some(p) = cur {
            let p_norm = normalize_windows_path(p);
            segments.push(p.to_path_buf());
            if p_norm == base_norm {
                break;
            }
            cur = p.parent();
        }
        segments.reverse();
        return segments;
    }

    // Outside `%ProgramData%\Verve`: check `dir` and any parent segments down from the nearest
    // existing root (excluding `%TEMP%` itself and drive roots so system mounts aren't false-positived).
    // `std::env::temp_dir()` ends with a separator on Windows (`GetTempPath2W`), while
    // `Path::parent()` never does: compare without trailing separators.
    let temp_norm = normalize_windows_path(&std::env::temp_dir())
        .trim_end_matches('\\')
        .to_owned();
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.parent().is_none() {
            break;
        }
        let p_norm = normalize_windows_path(p);
        if p_norm == temp_norm {
            break;
        }
        segments.push(p.to_path_buf());
        cur = p.parent();
    }
    segments.reverse();
    segments
}

/// Rejects any symlink, junction, or reparse point along `dir` or its checked parent segments.
pub(crate) fn reject_reparse_in_dir_ancestry(dir: &Path) -> io::Result<()> {
    for segment in collect_checked_dir_segments(dir) {
        if is_reparse_or_symlink(&segment) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to use directory '{}' because '{}' is a reparse point or symlink",
                    dir.display(),
                    segment.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Applies `PROTECTED_DIR_SDDL` (`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`) to an existing directory
/// via `SetNamedSecurityInfoW` with `DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION`,
/// stripping inherited or pre-created `Users` / `CREATOR OWNER` ACEs.
pub(crate) fn apply_protected_dacl(path: &Path) -> io::Result<()> {
    let sd = PipeSecurityDescriptor::from_sddl(PROTECTED_DIR_SDDL)?;
    let mut dacl_present: i32 = 0;
    let mut p_dacl: *mut ACL = std::ptr::null_mut();
    let mut dacl_defaulted: i32 = 0;
    // SAFETY: `sd.raw` is a valid security descriptor allocated by Win32 SDDL conversion.
    let ok = unsafe {
        GetSecurityDescriptorDacl(
            sd.raw,
            &raw mut dacl_present,
            &raw mut p_dacl,
            &raw mut dacl_defaulted,
        )
    };
    if ok == 0 || dacl_present == 0 || p_dacl.is_null() {
        return Err(io::Error::last_os_error());
    }

    let mut wide = wide_null(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated UTF-16 and `p_dacl` lives for the duration of `sd`.
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            p_dacl,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// Ensures `dir` exists as a non-reparse directory, verifying every parent segment under
/// `%ProgramData%\Verve` against reparse/junction tampering and enforcing `PROTECTED_DIR_SDDL`
/// even when the directory was pre-created.
///
/// Fails closed when elevated (`LocalSystem` / Admin) or when operating under `%ProgramData%\Verve`.
pub(crate) fn ensure_protected_dir(dir: &Path) -> io::Result<()> {
    reject_reparse_in_dir_ancestry(dir)?;

    let under_program_data = is_under_program_data_verve(dir);
    let elevated = is_running_as_system_or_elevated();
    let require_hardened_acl = elevated || under_program_data;

    if !require_hardened_acl {
        if dir.is_dir() {
            return Ok(());
        }
        std::fs::create_dir_all(dir)?;
        reject_reparse_in_dir_ancestry(dir)?;
        return Ok(());
    }

    // Ensure non-Verve ancestor (e.g. `%ProgramData%` itself) exists before hardening Verve segments.
    let segments = collect_checked_dir_segments(dir);
    if let Some(first) = segments.first()
        && let Some(root_parent) = first.parent()
        && !root_parent.as_os_str().is_empty()
        && !root_parent.exists()
    {
        std::fs::create_dir_all(root_parent)?;
    }

    let sd = PipeSecurityDescriptor::from_sddl(PROTECTED_DIR_SDDL)?;
    for segment in &segments {
        if is_reparse_or_symlink(segment) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to use reparse/symlink directory '{}'",
                    segment.display()
                ),
            ));
        }

        let pre_existing = segment.exists();
        if !pre_existing {
            let wide = wide_null(segment.as_os_str());
            let mut sa = sd.security_attributes();
            // SAFETY: `wide` is NUL-terminated UTF-16 and `sa` points to a live descriptor.
            let created = unsafe { CreateDirectoryW(wide.as_ptr(), &raw mut sa) };
            if created == 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(err);
                }
            }
        }

        // Re-verify after creation/existence check. Under `%ProgramData%\Verve` ALWAYS enforce the
        // protected DACL on every pre-existing or newly created segment (fail closed). Elsewhere
        // only harden `dir` itself and segments created here: never rewrite (and recursively
        // propagate) DACLs on pre-existing ancestors such as a user profile or `C:\Windows`.
        if is_reparse_or_symlink(segment) || !segment.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "path '{}' is not a regular non-reparse directory",
                    segment.display()
                ),
            ));
        }
        if under_program_data || !pre_existing || segment.as_path() == dir {
            apply_protected_dacl(segment)?;
        }
    }

    Ok(())
}

/// System variables forwarded from the service environment to the kernel when present.
///
/// `SystemRoot` / `windir` are required by Winsock, DNS and certificate APIs; the rest are
/// standard machine-wide paths that system libraries and child tools may consult.
const FORWARDED_KERNEL_ENV_VARS: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ProgramData",
    "ALLUSERSPROFILE",
    "ComSpec",
    "PATHEXT",
];

/// Returns the minimal environment passed to the privileged kernel on Windows.
///
/// Starts from nothing (the caller uses `env_clear`), forwards [`FORWARDED_KERNEL_ENV_VARS`],
/// pins `PATH` to `System32`, the Windows directory and `System32\Wbem`, and points
/// `TEMP` / `TMP` at the service-private `tmp_dir`. Variables Mihomo reads as overrides
/// (`SAFE_PATHS`, `CLASH_*`, `HTTP(S)_PROXY`, ...) are therefore never inherited.
pub(crate) fn kernel_environment(tmp_dir: &Path) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = FORWARDED_KERNEL_ENV_VARS
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (OsString::from(name), value)))
        .collect();
    let system_root = std::env::var_os("SystemRoot")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    if !env.iter().any(|(name, _)| name == "SystemRoot") {
        env.push(("SystemRoot".into(), system_root.clone().into_os_string()));
    }
    let path = [
        system_root.join("System32"),
        system_root.clone(),
        system_root.join(r"System32\Wbem"),
    ];
    if let Ok(joined) = std::env::join_paths(path) {
        env.push(("PATH".into(), joined));
    }
    env.push(("TEMP".into(), tmp_dir.as_os_str().to_owned()));
    env.push(("TMP".into(), tmp_dir.as_os_str().to_owned()));
    env
}

/// Configures platform-specific child spawn flags and the controller Named Pipe SDDL for Mihomo.
///
/// The controller pipe (`LISTEN_NAMEDPIPE_SDDL`) only admits `SYSTEM`, Administrators, and the
/// owner account, so other local users cannot drive the privileged kernel.
pub(crate) fn configure_kernel_command(cmd: &mut Command, owner: Option<&str>) {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    cmd.env("LISTEN_NAMEDPIPE_SDDL", build_kernel_pipe_sddl(owner));
}

/// Returns the account that should be granted client access besides `SYSTEM` / Administrators:
/// the configured owner, or the current process user when running unprivileged (`--daemon`).
fn effective_owner_sid(owner: Option<&str>) -> Option<String> {
    if let Some(sid) = owner.filter(|sid| is_valid_sid_string(sid)) {
        return Some(sid.to_owned());
    }
    current_process_user_sid()
        .ok()
        .filter(|sid| sid != LOCAL_SYSTEM_SID)
}

/// Builds the SDDL for Mihomo's controller Named Pipe: `SYSTEM` + Administrators full control and
/// the owner the hardened client mask (no `FILE_CREATE_PIPE_INSTANCE`).
pub(crate) fn build_kernel_pipe_sddl(owner: Option<&str>) -> String {
    let mut sddl = String::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    if let Some(sid) = effective_owner_sid(owner)
        && sid != BUILTIN_ADMINS_SID
    {
        sddl.push_str(&format!("(A;;{HARDENED_PIPE_CLIENT_ACCESS_HEX};;;{sid})"));
    }
    sddl
}

/// Returns `true` when `raw` looks like a string SID (`S-1-<digits>(-<digits>)*`).
pub(crate) fn is_valid_sid_string(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("S-1-") else {
        return false;
    };
    raw.len() <= 184
        && !rest.is_empty()
        && rest
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

static CONSOLE_CTRL_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();

unsafe extern "system" fn ignore_ctrl_break_handler(_ctrl_type: u32) -> i32 {
    1
}

/// Attempts to deliver a graceful `CTRL_BREAK_EVENT` to a child process group on Windows.
///
/// When running in Session 0 (no attached console, such as under Windows SCM), temporarily
/// attaches to the child's `CREATE_NO_WINDOW` console via `AttachConsole(pid)` (with brief
/// retries for transient console initialization races) under a process-wide mutex, suppresses
/// self-delivery, sends `CTRL_BREAK_EVENT` to process group `pid`, and detaches via
/// `FreeConsole()`.
///
/// Returns `true` only if Win32 reported that the control event was delivered.
pub(crate) fn request_graceful_stop(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    let lock = CONSOLE_CTRL_LOCK.get_or_init(|| StdMutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

    // SAFETY: Protected by `CONSOLE_CTRL_LOCK`; `AttachConsole` only succeeds when the current
    // process has no console (Session 0 service). If it fails with `ERROR_ACCESS_DENIED`, the
    // caller already owns an interactive console which we MUST NOT detach via `FreeConsole()`.
    let mut attached = false;
    for attempt in 0..ATTACH_CONSOLE_RETRY_ATTEMPTS {
        if unsafe { AttachConsole(pid) } != 0 {
            attached = true;
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            break;
        }
        if attempt + 1 < ATTACH_CONSOLE_RETRY_ATTEMPTS {
            std::thread::sleep(ATTACH_CONSOLE_RETRY_DELAY);
        }
    }

    if attached {
        // SAFETY: Suppress CTRL_C / CTRL_BREAK handling in our own service process while attached
        // to the child console, then detach before returning.
        unsafe {
            let _ = SetConsoleCtrlHandler(None, 1);
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 1);
        }
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0 };
        unsafe {
            let _ = FreeConsole();
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 0);
            let _ = SetConsoleCtrlHandler(None, 0);
        }
        return sent;
    }

    // Fallback when running interactively with an existing console (e.g. `--daemon` in terminal).
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 1);
    }
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0 };
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_break_handler), 0);
    }
    sent
}

/// Queries the normalized executable path and 100ns creation timestamp of a live Windows process.
pub(crate) fn query_process_identity(pid: u32) -> Option<(String, u64)> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let guard = OwnedHandle(raw);

    let mut creation: FILETIME = unsafe { std::mem::zeroed() };
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    // SAFETY: Valid process handle and FILETIME output pointers.
    let times_ok = unsafe {
        GetProcessTimes(
            guard.0,
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if times_ok == 0 {
        return None;
    }
    let creation_time =
        (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);

    let mut buf = vec![0u16; 1024];
    let mut len = u32::try_from(buf.len()).unwrap_or(1024);
    // SAFETY: `buf` has capacity `len` UTF-16 code units.
    let name_ok = unsafe { QueryFullProcessImageNameW(guard.0, 0, buf.as_mut_ptr(), &raw mut len) };
    if name_ok == 0 || len == 0 {
        return None;
    }
    let path_str = String::from_utf16_lossy(&buf[..len as usize]);
    Some((normalize_windows_path(Path::new(&path_str)), creation_time))
}

/// Captures the Win32 100ns process creation timestamp for `pid` for orphan verification.
pub(crate) fn current_process_creation_time(pid: u32) -> Option<u64> {
    query_process_identity(pid).map(|(_, ts)| ts)
}

/// Verifies `pid` still refers to the recorded executable (and creation time) before terminating it.
pub(crate) fn terminate_verified_orphan(
    pid: u32,
    expected_exe: &str,
    expected_creation_time: Option<u64>,
) -> bool {
    let Some((actual_exe, actual_creation)) = query_process_identity(pid) else {
        return false;
    };
    let expected_norm = normalize_windows_path(Path::new(expected_exe));
    if actual_exe != expected_norm {
        tracing::info!(
            pid,
            actual = %actual_exe,
            expected = %expected_norm,
            "skipping orphan termination because PID was reused by another executable"
        );
        return false;
    }
    if let Some(expected_ts) = expected_creation_time
        && expected_ts != actual_creation
    {
        tracing::info!(
            pid,
            actual_ts = actual_creation,
            expected_ts,
            "skipping orphan termination because process creation timestamp changed"
        );
        return false;
    }

    // SAFETY: Opening verified orphan process handle for termination.
    let raw = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if raw.is_null() {
        tracing::warn!(
            pid,
            error = %io::Error::last_os_error(),
            "failed to open orphaned kernel process for termination"
        );
        return false;
    }
    let guard = OwnedHandle(raw);
    // SAFETY: `guard.0` is an owned process handle with `PROCESS_TERMINATE`.
    let terminated = unsafe { TerminateProcess(guard.0, 1) != 0 };
    if !terminated {
        tracing::warn!(
            pid,
            error = %io::Error::last_os_error(),
            "TerminateProcess failed for orphaned kernel process"
        );
    }
    terminated
}

/// Returns `true` when `canon_path` resides inside a standard non-user-writable Windows install
/// directory (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, or `%ProgramData%\Verve`)
/// where `--trusted-dir` alone is safe without `--allow-sha256` pinning.
///
/// Mirrors `verve_core`'s `is_non_user_writable_install_dir` whitelist exactly so custom drives
/// (such as `D:\Apps\Verve`) and portable directories are classified identically on both sides.
pub(crate) fn is_protected_windows_install_path(canon_path: &Path) -> bool {
    let normalized = normalize_windows_path(canon_path);
    let normalized_trimmed = normalized.trim_end_matches('\\');
    if normalized_trimmed.is_empty() {
        return false;
    }

    let mut protected_roots: Vec<String> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(raw) = std::env::var_os(var)
            && !raw.is_empty()
        {
            let env_path = std::fs::canonicalize(Path::new(&raw))
                .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
            let clean = normalize_windows_path(&env_path)
                .trim_end_matches('\\')
                .to_owned();
            if !clean.is_empty() && !protected_roots.contains(&clean) {
                protected_roots.push(clean);
            }
        }
    }

    if let Some(raw) = std::env::var_os("ProgramData")
        && !raw.is_empty()
    {
        let env_path = std::fs::canonicalize(Path::new(&raw))
            .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
        let clean = normalize_windows_path(&env_path)
            .trim_end_matches('\\')
            .to_owned();
        if !clean.is_empty() {
            let verve_program_data = format!("{clean}\\verve");
            if !protected_roots.contains(&verve_program_data) {
                protected_roots.push(verve_program_data);
            }
        }
    }

    protected_roots.iter().any(|root| {
        normalized_trimmed == root
            || normalized_trimmed
                .strip_prefix(root.as_str())
                .is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// Returns `true` when `canon_path` lies outside the standard non-user-writable Windows install
/// directories and therefore requires explicit `--allow-sha256` pinning.
pub(crate) fn is_unprivileged_user_writable_path(canon_path: &Path) -> bool {
    !is_protected_windows_install_path(canon_path)
}

pub(crate) fn normalize_windows_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or(raw);
    stripped.to_ascii_lowercase()
}

/// RAII handle to a Windows Job Object configured with `KILL_ON_JOB_CLOSE`.
#[derive(Debug)]
pub(crate) struct KillOnCloseJob(HANDLE);

// SAFETY: Windows Job Object handles are kernel objects safe to send/drop across threads.
unsafe impl Send for KillOnCloseJob {}
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    pub(crate) fn attach(process_handle: RawHandle) -> Result<Self, io::Error> {
        // SAFETY: Null security attributes and unnamed job object are valid for CreateJobObjectW.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `info` is properly initialized for `JobObjectExtendedLimitInformation`.
        let set_ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .expect("job info size fits in u32"),
            )
        };
        if set_ok == 0 {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(job) };
            return Err(err);
        }

        // SAFETY: `job` is valid and `process_handle` belongs to the newly spawned child.
        let assign_ok = unsafe { AssignProcessToJobObject(job, process_handle as HANDLE) };
        if assign_ok == 0 {
            let err = io::Error::last_os_error();
            unsafe { CloseHandle(job) };
            return Err(err);
        }

        Ok(Self(job))
    }

    #[cfg(test)]
    pub(crate) fn is_kill_on_close_enabled(&self) -> Result<bool, io::Error> {
        use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned_len: u32 = 0;
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .expect("job info size fits in u32"),
                &raw mut returned_len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) != 0)
    }

    #[cfg(test)]
    pub(crate) fn contains_pid(&self, pid: u32) -> Result<bool, io::Error> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
        };

        #[repr(C)]
        struct PidListBuffer {
            header: JOBOBJECT_BASIC_PROCESS_ID_LIST,
            extra_pids: [usize; 15],
        }

        let mut buf: PidListBuffer = unsafe { std::mem::zeroed() };
        let mut returned_len: u32 = 0;
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                (&raw mut buf).cast(),
                u32::try_from(std::mem::size_of::<PidListBuffer>())
                    .expect("pid list buffer size fits in u32"),
                &raw mut returned_len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let count = (buf.header.NumberOfProcessIdsInList as usize).min(16);
        let pids = unsafe { std::slice::from_raw_parts(buf.header.ProcessIdList.as_ptr(), count) };
        Ok(pids.contains(&(pid as usize)))
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Job Object handle from `CreateJobObjectW`.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Verified local peer credentials extracted from a connected Windows Named Pipe client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsPeerCredentials {
    /// Client OS process ID reported by `GetNamedPipeClientProcessId`.
    pub(crate) pid: u32,
    /// String form of the client process/impersonation token's user SID.
    pub(crate) user_sid: String,
    /// Whether the client token runs inside an AppContainer sandbox.
    pub(crate) is_app_container: bool,
    /// Whether the client token has an enabled (elevated) `BUILTIN\Administrators` group.
    pub(crate) is_admin: bool,
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 handle opened by this module.
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct LocalAllocBuf(*mut c_void);

impl Drop for LocalAllocBuf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree`.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

struct ImpersonationGuard;

impl Drop for ImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: Reverts thread impersonation acquired via `ImpersonateNamedPipeClient`.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

/// Owned Win32 `SECURITY_DESCRIPTOR` parsed from an SDDL string.
pub(crate) struct PipeSecurityDescriptor {
    raw: PSECURITY_DESCRIPTOR,
}

// SAFETY: The immutable security descriptor memory allocated by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is thread-safe to read and free.
unsafe impl Send for PipeSecurityDescriptor {}
unsafe impl Sync for PipeSecurityDescriptor {}

impl PipeSecurityDescriptor {
    /// Parses `sddl` via `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
    pub(crate) fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide = wide_null(OsStr::new(sddl));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16 and `sd` receives the allocated descriptor.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &raw mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw: sd })
    }

    /// Builds a `SECURITY_ATTRIBUTES` structure pointing to this descriptor.
    pub(crate) fn security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>())
                .expect("SECURITY_ATTRIBUTES size fits in u32"),
            lpSecurityDescriptor: self.raw,
            bInheritHandle: 0,
        }
    }
}

impl Drop for PipeSecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe { LocalFree(self.raw as HLOCAL) };
        }
    }
}

/// Builds the protected Windows SDDL applied to the `verve-service` Named Pipe.
///
/// Only `SYSTEM`, `BUILTIN\Administrators` (elevated tokens), the server account itself (when
/// running unprivileged via `--daemon`), and the owner account recorded at install time are
/// admitted. The owner receives the hardened mask `0x0012019b` (`FILE_GENERIC_READ |
/// FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA`, no `FILE_CREATE_PIPE_INSTANCE`) so it
/// can never squat pipe instances. Network logons are explicitly denied.
pub(crate) fn build_pipe_sddl(server_sid: &str, owner_sid: Option<&str>) -> String {
    let mut sddl = String::from("D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)");
    let is_well_known = |sid: &str| sid == LOCAL_SYSTEM_SID || sid == BUILTIN_ADMINS_SID;
    if is_valid_sid_string(server_sid) && !is_well_known(server_sid) {
        sddl.push_str(&format!("(A;;GA;;;{server_sid})"));
    }
    if let Some(owner) = owner_sid
        && is_valid_sid_string(owner)
        && !is_well_known(owner)
        && !owner.eq_ignore_ascii_case(server_sid)
    {
        sddl.push_str(&format!("(A;;{HARDENED_PIPE_CLIENT_ACCESS_HEX};;;{owner})"));
    }
    sddl
}

/// Evaluates whether a connected Windows Named Pipe client is authorized to talk to the server.
///
/// Defense in depth on top of the pipe DACL: admits `SYSTEM`, the server account, the configured
/// owner, and tokens with an enabled Administrators group; rejects AppContainer tokens and
/// unresolvable client PIDs.
pub(crate) fn is_windows_peer_authorized(
    server_sid: &str,
    owner_sid: Option<&str>,
    peer: &WindowsPeerCredentials,
) -> bool {
    if peer.pid == 0 || peer.is_app_container {
        return false;
    }
    let sid = peer.user_sid.as_str();
    if sid.is_empty() {
        return false;
    }
    sid == LOCAL_SYSTEM_SID
        || sid.eq_ignore_ascii_case(server_sid)
        || owner_sid.is_some_and(|owner| owner.eq_ignore_ascii_case(sid))
        || peer.is_admin
}

/// Returns the string SID of the current process's user token.
pub(crate) fn current_process_user_sid() -> io::Result<String> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not need closing.
    let current_proc = unsafe { GetCurrentProcess() };
    let info = query_process_token_info(current_proc)?;
    Ok(info.user_sid)
}

/// Attempts to query the user SID of the active interactive console session via
/// `WTSGetActiveConsoleSessionId` + `WTSQueryUserToken`.
///
/// Succeeds when running under `LocalSystem` (which holds `SE_TCB_NAME`) so service installs or
/// upgrades running from Session 0 can discover the logged-in desktop user; returns `None` when
/// invoked from a standard elevated Administrator UAC process without `SE_TCB_NAME`.
pub(crate) fn active_console_user_sid() -> Option<String> {
    // SAFETY: `WTSGetActiveConsoleSessionId` takes no parameters and returns `0xFFFF_FFFF` when
    // no interactive console session is attached.
    let session_id = unsafe { WTSGetActiveConsoleSessionId() };
    if session_id == u32::MAX {
        return None;
    }
    let mut token_raw: HANDLE = std::ptr::null_mut();
    // SAFETY: `token_raw` receives a primary user token handle on success.
    let ok = unsafe { WTSQueryUserToken(session_id, &raw mut token_raw) };
    if ok == 0 || token_raw.is_null() {
        return None;
    }
    let token = OwnedHandle(token_raw);
    query_token_info(token.0)
        .ok()
        .map(|info| info.user_sid)
        .filter(|sid| {
            is_valid_sid_string(sid) && sid != LOCAL_SYSTEM_SID && sid != BUILTIN_ADMINS_SID
        })
}

/// Inspects the connected client PID and token credentials for a Windows Named Pipe server handle.
///
/// Prefers `ImpersonateNamedPipeClient` + `OpenThreadToken` to inspect the exact pipe connection
/// token. If called before the first read (when Windows returns `ERROR_CANNOT_IMPERSONATE`), falls
/// back to `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` and re-verifies the pipe client PID
/// afterward to eliminate PID-reuse races.
pub(crate) fn inspect_pipe_peer_credentials(
    pipe_handle: RawHandle,
) -> io::Result<WindowsPeerCredentials> {
    let mut client_pid: u32 = 0;
    // SAFETY: `pipe_handle` is a valid connected Named Pipe server handle.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe_handle as HANDLE, &raw mut client_pid) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if client_pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "named pipe client reported zero PID",
        ));
    }

    // Attempt direct pipe token impersonation first.
    // SAFETY: `pipe_handle` is a live connected server pipe handle.
    let imp_ok = unsafe { ImpersonateNamedPipeClient(pipe_handle as HANDLE) };
    if imp_ok != 0 {
        let _revert = ImpersonationGuard;
        let mut thread_token: HANDLE = std::ptr::null_mut();
        // SAFETY: Opening the impersonation token of the current thread with `OpenAsSelf = TRUE`.
        let tok_ok =
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &raw mut thread_token) };
        if tok_ok != 0 && !thread_token.is_null() {
            let token_guard = OwnedHandle(thread_token);
            let info = query_token_info(token_guard.0)?;
            return Ok(WindowsPeerCredentials {
                pid: client_pid,
                user_sid: info.user_sid,
                is_app_container: info.is_app_container,
                is_admin: info.is_admin,
            });
        }
    } else {
        let imp_err = io::Error::last_os_error();
        if imp_err.raw_os_error() != Some(ERROR_CANNOT_IMPERSONATE as i32) {
            tracing::debug!(
                pid = client_pid,
                error = %imp_err,
                "ImpersonateNamedPipeClient failed; falling back to verified process token query"
            );
        }
    }

    // Fallback when pipe has not received its first byte yet (`ERROR_CANNOT_IMPERSONATE`).
    // SAFETY: `PROCESS_QUERY_LIMITED_INFORMATION` opens a read-only process handle.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
    if proc_handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let proc_guard = OwnedHandle(proc_handle);
    let info = query_process_token_info(proc_guard.0)?;

    // Re-check pipe client PID to ensure the handle still belongs to the same process.
    let mut verify_pid: u32 = 0;
    let verify_ok =
        unsafe { GetNamedPipeClientProcessId(pipe_handle as HANDLE, &raw mut verify_pid) };
    if verify_ok == 0 || verify_pid != client_pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "named pipe client PID changed during credential inspection",
        ));
    }

    Ok(WindowsPeerCredentials {
        pid: client_pid,
        user_sid: info.user_sid,
        is_app_container: info.is_app_container,
        is_admin: info.is_admin,
    })
}

struct TokenInfo {
    user_sid: String,
    is_app_container: bool,
    is_admin: bool,
}

fn query_process_token_info(process: HANDLE) -> io::Result<TokenInfo> {
    let mut token_raw: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is a valid process handle and `TOKEN_QUERY` is read-only.
    let open_ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token_raw) };
    if open_ok == 0 || token_raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token_raw);
    query_token_info(token.0)
}

/// Reads a variable-length `GetTokenInformation` class into a `usize`-aligned buffer.
fn read_token_information(token: HANDLE, class: i32) -> io::Result<Vec<usize>> {
    let mut needed: u32 = 0;
    // SAFETY: Initial size query with null buffer returns required byte count in `needed`.
    unsafe {
        GetTokenInformation(token, class, std::ptr::null_mut(), 0, &raw mut needed);
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let word_count = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut aligned_buf = vec![0usize; word_count];
    // SAFETY: `aligned_buf` has `align_of::<usize>()` alignment and at least `needed` bytes.
    let ok = unsafe {
        GetTokenInformation(
            token,
            class,
            aligned_buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(aligned_buf)
}

/// Returns `true` when `token` carries an enabled (not deny-only) `BUILTIN\Administrators` group,
/// i.e. it is an elevated administrator token.
fn token_has_enabled_admin_group(token: HANDLE) -> bool {
    let Ok(buf) = read_token_information(token, TokenGroups) else {
        return false;
    };
    // SAFETY: `GetTokenInformation(TokenGroups)` populated a valid `TOKEN_GROUPS` at buffer start
    // whose `Groups` array has `GroupCount` entries inside `buf`.
    let groups = unsafe {
        let header = &*(buf.as_ptr().cast::<TOKEN_GROUPS>());
        std::slice::from_raw_parts(header.Groups.as_ptr(), header.GroupCount as usize)
    };
    groups.iter().any(|group| {
        let enabled = (group.Attributes & SE_GROUP_ENABLED) != 0
            && (group.Attributes & SE_GROUP_USE_FOR_DENY_ONLY) == 0;
        // SAFETY: `group.Sid` points into `buf`, which outlives this call.
        enabled && unsafe { IsWellKnownSid(group.Sid, WinBuiltinAdministratorsSid) } != 0
    })
}

fn query_token_info(token: HANDLE) -> io::Result<TokenInfo> {
    let aligned_buf = read_token_information(token, TokenUser)?;

    // SAFETY: `GetTokenInformation(TokenUser)` populated a valid `TOKEN_USER` at buffer start.
    let token_user = unsafe { &*(aligned_buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_wide_ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `token_user.User.Sid` points into `aligned_buf` which remains live.
    let sid_ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &raw mut sid_wide_ptr) };
    if sid_ok == 0 || sid_wide_ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _sid_guard = LocalAllocBuf(sid_wide_ptr.cast());

    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` produces a NUL-terminated UTF-16 string.
    while unsafe { *sid_wide_ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `sid_wide_ptr` is valid for `len` `u16` elements.
    let slice = unsafe { std::slice::from_raw_parts(sid_wide_ptr, len) };
    let user_sid = String::from_utf16_lossy(slice);

    let mut app_container_flag: u32 = 0;
    let mut ret_len: u32 = 0;
    // SAFETY: `app_container_flag` is a valid `u32` output buffer for `TokenIsAppContainer`.
    let ac_ok = unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            (&raw mut app_container_flag).cast(),
            u32::try_from(std::mem::size_of::<u32>()).expect("u32 size fits in u32"),
            &raw mut ret_len,
        )
    };
    let is_app_container = ac_ok != 0 && app_container_flag != 0;

    Ok(TokenInfo {
        user_sid,
        is_app_container,
        is_admin: token_has_enabled_admin_group(token),
    })
}

/// Creates a Named Pipe server instance protected by `security_desc` and rejecting remote clients.
pub(crate) fn create_secured_pipe_server(
    endpoint: &str,
    first_instance: bool,
    security_desc: &PipeSecurityDescriptor,
) -> io::Result<NamedPipeServer> {
    let mut sa = security_desc.security_attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    // SAFETY: `sa` points to a valid `SECURITY_ATTRIBUTES` whose `lpSecurityDescriptor` stays
    // alive throughout this synchronous `CreateNamedPipeW` call.
    unsafe { opts.create_with_security_attributes_raw(endpoint, (&raw mut sa).cast()) }
}

fn is_transient_lock_error(err: &io::Error) -> bool {
    let code = err.raw_os_error();
    code == Some(ERROR_ACCESS_DENIED as i32) || code == Some(ERROR_SHARING_VIOLATION as i32)
}

/// Builds a sibling displaced filename that preserves the original file's name and extension
/// (for example `geoip.metadb.<ts>.displaced` or `verve-service.exe.<ts>.displaced`).
fn displaced_sibling_path(dest: &Path, ts_ms: u128) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(OsStr::to_os_string)
        .unwrap_or_else(|| OsString::from("file"));
    name.push(format!(".{ts_ms}.displaced"));
    dest.with_file_name(name)
}

/// Atomically replaces `dest` with `staged`, retrying briefly on transient antivirus/Defender
/// sharing locks BEFORE displacing a genuinely locked target to `<name>.<ts>.displaced`.
pub(crate) fn replace_file_with_displace(staged: &Path, dest: &Path) -> io::Result<()> {
    let staged_w = wide_null(staged.as_os_str());
    let dest_w = wide_null(dest.as_os_str());

    let mut last_err: Option<io::Error> = None;
    for (idx, &delay_ms) in std::iter::once(&0u64)
        .chain(REPLACE_FILE_AV_RETRY_DELAYS_MS.iter())
        .enumerate()
    {
        if idx > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        // SAFETY: Both wide paths are NUL-terminated UTF-16 buffers alive for the call.
        let ok = unsafe {
            MoveFileExW(
                staged_w.as_ptr(),
                dest_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if !is_transient_lock_error(&err) {
            return Err(err);
        }
        last_err = Some(err);
    }

    let first_err = last_err.unwrap_or_else(io::Error::last_os_error);
    if !dest.exists() {
        return Err(first_err);
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let displaced = displaced_sibling_path(dest, ts);
    let displaced_w = wide_null(displaced.as_os_str());
    // SAFETY: Moving a running/locked executable to a sibling `*.displaced` name is permitted on Windows.
    let displace_ok = unsafe {
        MoveFileExW(
            dest_w.as_ptr(),
            displaced_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if displace_ok == 0 {
        return Err(io::Error::last_os_error());
    }

    let retry_ok = unsafe {
        MoveFileExW(
            staged_w.as_ptr(),
            dest_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if retry_ok == 0 {
        let retry_err = io::Error::last_os_error();
        // Best-effort restore displaced original on failure.
        let _ = unsafe {
            MoveFileExW(
                displaced_w.as_ptr(),
                dest_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING,
            )
        };
        return Err(retry_err);
    }

    Ok(())
}

/// Removes leftover `*.displaced` files from previous locked-EXE or runtime asset upgrades.
pub(crate) fn sweep_displaced_binaries(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.ends_with(".displaced"))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn stage_service_binary(current_exe: &Path) -> io::Result<PathBuf> {
    let service_dir = windows_program_data_verve_dir().join("service");
    ensure_protected_dir(&service_dir)?;
    sweep_displaced_binaries(&service_dir);

    let dest = service_dir.join("verve-service.exe");
    let same_file = match (
        std::fs::canonicalize(current_exe),
        std::fs::canonicalize(&dest),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same_file {
        return Ok(to_spawn_path(&dest));
    }

    let staged = service_dir.join(format!("verve-service.exe.staging.{}", std::process::id()));
    std::fs::copy(current_exe, &staged)?;
    if let Err(err) = replace_file_with_displace(&staged, &dest) {
        let _ = std::fs::remove_file(&staged);
        return Err(err);
    }
    Ok(to_spawn_path(&dest))
}

/// Returns `true` when the managed Windows Defender Firewall rule currently exists and points to
/// `program_path`.
fn is_firewall_rule_matching(netsh: &Path, program_path: &Path) -> bool {
    let name_arg = format!("name={WINDOWS_FIREWALL_RULE_NAME}");
    let Ok(out) = std::process::Command::new(netsh)
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &name_arg,
            "verbose",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    let expected = normalize_windows_path(program_path);
    !expected.is_empty() && stdout.contains(&expected)
}

/// Verifies and (re)applies the Windows Defender Firewall inbound allow rule for a Mihomo binary
/// path using `%SystemRoot%\System32\netsh.exe`.
pub(crate) fn ensure_mihomo_firewall_rule(mihomo_bin: &Path) {
    let clean = to_spawn_path(mihomo_bin);
    if !clean.is_file() {
        return;
    }
    let netsh = system_netsh_path();
    if is_firewall_rule_matching(&netsh, &clean) {
        return;
    }

    let program_arg = format!("program={}", clean.display());
    let name_arg = format!("name={WINDOWS_FIREWALL_RULE_NAME}");

    let _ = std::process::Command::new(&netsh)
        .args(["advfirewall", "firewall", "delete", "rule", &name_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match std::process::Command::new(&netsh)
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &name_arg,
            "dir=in",
            "action=allow",
            "profile=any",
            &program_arg,
            "enable=yes",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {
            tracing::info!(
                program = %clean.display(),
                rule = WINDOWS_FIREWALL_RULE_NAME,
                "configured Windows Firewall inbound allow rule for Mihomo"
            );
        }
        Ok(status) => {
            tracing::warn!(
                program = %clean.display(),
                code = ?status.code(),
                "netsh advfirewall add rule exited non-zero"
            );
        }
        Err(err) => {
            tracing::warn!(
                program = %clean.display(),
                error = %err,
                "failed to execute netsh for Windows Firewall rule"
            );
        }
    }
}

/// Removes the managed Windows Defender Firewall rule during uninstall.
pub(crate) fn remove_mihomo_firewall_rule() {
    let netsh = system_netsh_path();
    let name_arg = format!("name={WINDOWS_FIREWALL_RULE_NAME}");
    let _ = std::process::Command::new(netsh)
        .args(["advfirewall", "firewall", "delete", "rule", &name_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn is_service_not_found(err: &windows_service::Error) -> bool {
    matches!(
        err,
        windows_service::Error::Winapi(io_err)
            if io_err.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32)
    )
}

fn is_service_marked_for_delete(err: &windows_service::Error) -> bool {
    matches!(
        err,
        windows_service::Error::Winapi(io_err)
            if io_err.raw_os_error() == Some(ERROR_SERVICE_MARKED_FOR_DELETE as i32)
    )
}

/// Runs `op` until it stops failing with `ERROR_SERVICE_MARKED_FOR_DELETE`, sleeping `delay`
/// between at most `attempts` tries. A just-deleted service stays registered until every open
/// handle (services.msc, a previous installer, ...) is closed.
fn retry_while_marked_for_delete<T>(
    attempts: u32,
    delay: Duration,
    mut op: impl FnMut() -> Result<T, windows_service::Error>,
) -> Result<T, windows_service::Error> {
    let mut remaining = attempts.max(1);
    loop {
        match op() {
            Err(err) if remaining > 1 && is_service_marked_for_delete(&err) => {
                remaining -= 1;
                tracing::info!(
                    service = WINDOWS_SERVICE_NAME,
                    "previous service is still marked for deletion; retrying"
                );
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
}

fn is_service_already_running(err: &windows_service::Error) -> bool {
    matches!(
        err,
        windows_service::Error::Winapi(io_err)
            if io_err.raw_os_error() == Some(ERROR_SERVICE_ALREADY_RUNNING as i32)
    )
}

/// Stops `service` and polls until it reaches `ServiceState::Stopped` (returning `true`) or
/// `timeout` elapses (returning `false`).
fn stop_service_and_wait(service: &Service, name: &str, timeout: Duration) -> bool {
    let Ok(status) = service.query_status() else {
        return true;
    };
    if status.current_state == ServiceState::Stopped {
        return true;
    }
    if status.current_state != ServiceState::StopPending
        && let Err(err) = service.stop()
    {
        tracing::debug!(service = name, error = %err, "pre-operation service.stop() returned error");
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match service.query_status() {
            Ok(st) if st.current_state == ServiceState::Stopped => return true,
            Ok(_) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => return true,
        }
    }
    tracing::warn!(
        service = name,
        "timed out waiting for Windows service to reach Stopped state"
    );
    false
}

/// Splits a Windows SCM command line into argument tokens, preserving spaces inside `"..."`.
pub(crate) fn split_windows_command_line(command_line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in command_line.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

/// Extracts all values following `flag` (e.g. `--trusted-dir` or `--allow-sha256`) from a
/// registered Windows SCM command line.
pub(crate) fn parse_flag_values_from_command_line(command_line: &str, flag: &str) -> Vec<String> {
    let tokens = split_windows_command_line(command_line);
    let mut values = Vec::new();
    let mut iter = tokens.into_iter();
    while let Some(token) = iter.next() {
        if token == flag
            && let Some(val) = iter.next()
            && !val.trim().is_empty()
        {
            values.push(val);
        }
    }
    values
}

fn is_valid_sha256_hex(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extracts the `--owner <SID>` value from a registered SCM command line, if present.
///
/// Used so an installer-driven reinstall (`verve-service --install` from NSIS, which cannot know
/// the desktop user's SID) keeps the owner recorded by the original in-app install.
pub(crate) fn parse_owner_from_command_line(command_line: &str) -> Option<String> {
    parse_flag_values_from_command_line(command_line, "--owner")
        .into_iter()
        .find(|sid| is_valid_sid_string(sid))
}

/// Resolves the effective `--trusted-dir` list and `--allow-sha256` pins for a Windows service
/// install or installer-driven upgrade.
///
/// - Explicit `--trusted-dir` / `--allow-sha256` values supplied by in-app install/repair are used
///   directly.
/// - During installer-driven upgrades (`preserve_existing_allowlist == true`, i.e. NSIS calling
///   `verve-service --install --trusted-dir "$INSTDIR"` without `--owner` / `--allow-sha256`):
///   - Any additional existing `--trusted-dir` directories that still exist on disk are preserved
///     so custom external kernel directories are not wiped by an app upgrade.
///   - Whenever the install directory is user-writable or the existing SCM config used
///     `--allow-sha256` pinning, the newly installed sibling `mihomo.exe` digest
///     (`sibling_kernel_sha256`) is automatically pinned so upgraded binaries pass allowlist checks
///     without requiring an extra manual UAC repair. Existing digests are also retained when an
///     external trusted directory is preserved.
pub(crate) fn resolve_windows_install_allowlist(
    explicit_trusted: Vec<PathBuf>,
    explicit_sha256: Vec<String>,
    preserve_existing_allowlist: bool,
    existing_command_line: Option<&str>,
    exe_dir: Option<&Path>,
    sibling_kernel_sha256: Option<&str>,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut effective_trusted: Vec<PathBuf> = Vec::new();
    let push_unique_dir = |list: &mut Vec<PathBuf>, dir: PathBuf| {
        let clean = to_spawn_path(&dir);
        let norm = normalize_windows_path(&clean);
        if !norm.is_empty() && !list.iter().any(|d| normalize_windows_path(d) == norm) {
            list.push(clean);
        }
    };

    for dir in explicit_trusted {
        push_unique_dir(&mut effective_trusted, dir);
    }

    let clean_exe_dir = exe_dir.map(to_spawn_path);
    if let Some(ref dir) = clean_exe_dir
        && !is_unprivileged_user_writable_path(dir)
    {
        push_unique_dir(&mut effective_trusted, dir.clone());
    }

    let mut has_external_preserved_dir = false;
    if preserve_existing_allowlist && let Some(cmd) = existing_command_line {
        let exe_norm = clean_exe_dir.as_deref().map(normalize_windows_path);
        for raw_dir in parse_flag_values_from_command_line(cmd, "--trusted-dir") {
            let candidate = PathBuf::from(&raw_dir);
            if candidate.is_dir() {
                let norm = normalize_windows_path(&to_spawn_path(&candidate));
                if exe_norm.as_deref() != Some(norm.as_str()) {
                    has_external_preserved_dir = true;
                }
                push_unique_dir(&mut effective_trusted, candidate);
            }
        }
    }

    let mut effective_sha256: Vec<String> = Vec::new();
    let push_unique_hash = |list: &mut Vec<String>, raw: &str| {
        let normalized = raw.trim().to_ascii_lowercase();
        if is_valid_sha256_hex(&normalized) && !list.iter().any(|h| h == &normalized) {
            list.push(normalized);
        }
    };

    if !explicit_sha256.is_empty() {
        for hex in &explicit_sha256 {
            push_unique_hash(&mut effective_sha256, hex);
        }
        return (effective_trusted, effective_sha256);
    }

    let existing_hashes: Vec<String> = if preserve_existing_allowlist {
        existing_command_line
            .map(|cmd| {
                parse_flag_values_from_command_line(cmd, "--allow-sha256")
                    .into_iter()
                    .filter(|h| is_valid_sha256_hex(h))
                    .map(|h| h.trim().to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let any_user_writable = clean_exe_dir
        .as_deref()
        .is_some_and(is_unprivileged_user_writable_path)
        || effective_trusted
            .iter()
            .any(|dir| is_unprivileged_user_writable_path(dir));
    let needs_pin = any_user_writable || !existing_hashes.is_empty();

    if needs_pin {
        if let Some(sibling_hash) = sibling_kernel_sha256 {
            push_unique_hash(&mut effective_sha256, sibling_hash);
        }
        if has_external_preserved_dir || effective_sha256.is_empty() {
            for old_hash in &existing_hashes {
                push_unique_hash(&mut effective_sha256, old_hash);
            }
        }
    }

    (effective_trusted, effective_sha256)
}

/// Resolves the Windows owner SID to persist in the SCM service command line:
///
/// 1. Explicit `--owner <SID>` CLI argument (if valid),
/// 2. Existing `--owner <SID>` already registered in SCM (so installer upgrades preserve the
///    original desktop owner),
/// 3. The installing process's own user SID when not running as `LocalSystem` (`S-1-5-18`) or
///    `BUILTIN\Administrators` (`S-1-5-32-544`), so UAC-elevated NSIS upgrades of legacy services
///    (registered before `--owner` existed) automatically backfill the desktop user's SID instead
///    of locking out non-elevated `verve-app.exe` with `ERROR_ACCESS_DENIED` (`os error 5`).
pub(crate) fn resolve_windows_install_owner(
    explicit_owner: Option<String>,
    existing_command_line: Option<&str>,
    installer_user_sid: Option<&str>,
) -> Option<String> {
    explicit_owner
        .filter(|sid| is_valid_sid_string(sid))
        .or_else(|| existing_command_line.and_then(parse_owner_from_command_line))
        .or_else(|| {
            installer_user_sid
                .filter(|sid| {
                    is_valid_sid_string(sid)
                        && *sid != LOCAL_SYSTEM_SID
                        && *sid != BUILTIN_ADMINS_SID
                })
                .map(str::to_owned)
        })
}

fn configure_service_recovery(service: &Service) {
    let actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(10),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(30),
            },
        ]),
    };
    if let Err(err) = service.update_failure_actions(actions) {
        tracing::warn!(error = %err, "failed to set Windows service failure recovery actions");
    }
    if let Err(err) = service.set_failure_actions_on_non_crash_failures(true) {
        tracing::warn!(
            error = %err,
            "failed to enable Windows service recovery on non-crash failures"
        );
    }
}

fn wait_for_service_ipc_ready(endpoint: &str, timeout: Duration) -> Result<(), CliError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let endpoint = endpoint.to_owned();
    rt.block_on(async move {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut last_err: Option<String> = None;

        while tokio::time::Instant::now() < deadline {
            match ClientOptions::new().open(&endpoint) {
                Ok(mut client) => {
                    let handshake = IpcRequest::Handshake {
                        client_proto_ver: PROTOCOL_VERSION,
                    };
                    let probe = tokio::time::timeout(Duration::from_secs(2), async {
                        write_frame(&mut client, &handshake).await?;
                        read_frame::<_, IpcResponse>(&mut client).await
                    })
                    .await;
                    match probe {
                        Ok(Ok(Some(IpcResponse::HandshakeAck { .. }))) => {
                            return Ok(());
                        }
                        Ok(Ok(other)) => {
                            last_err = Some(format!("unexpected handshake reply: {other:?}"));
                        }
                        Ok(Err(err)) => {
                            last_err = Some(err.to_string());
                        }
                        Err(_) => {
                            last_err = Some("handshake probe timed out".into());
                        }
                    }
                }
                Err(err) => {
                    last_err = Some(err.to_string());
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        Err(CliError::ServiceManager(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "installed service '{WINDOWS_SERVICE_NAME}' did not become ready at '{endpoint}' within {}s (last error: {})",
                timeout.as_secs(),
                last_err.unwrap_or_else(|| "unknown".into())
            ),
        )))
    })
}

/// Builds the SCM `launch_arguments` for `verve-service --windows-service`.
///
/// Intentionally does NOT forward `--log-file` from the installer invocation so the `LocalSystem`
/// daemon always writes to its protected default log path (`%ProgramData%\Verve\logs\verve-service.log`)
/// rather than a user-writable temporary installer diagnostic path.
pub(crate) fn build_windows_service_launch_arguments(
    ipc_endpoint: Option<&str>,
    effective_trusted: &[PathBuf],
    allowed_sha256_hex: &[String],
    runtime_dir: Option<&Path>,
    owner: Option<&str>,
) -> Vec<OsString> {
    let mut launch_arguments: Vec<OsString> = vec![OsString::from("--windows-service")];
    if let Some(endpoint) = ipc_endpoint {
        launch_arguments.push(OsString::from("--ipc-endpoint"));
        launch_arguments.push(OsString::from(endpoint));
    }
    if let Some(sid) = owner {
        launch_arguments.push(OsString::from("--owner"));
        launch_arguments.push(OsString::from(sid));
    }
    for dir in effective_trusted {
        launch_arguments.push(OsString::from("--trusted-dir"));
        launch_arguments.push(dir.as_os_str().to_os_string());
    }
    for hex in allowed_sha256_hex {
        let trimmed = hex.trim();
        if !trimmed.is_empty() {
            launch_arguments.push(OsString::from("--allow-sha256"));
            launch_arguments.push(OsString::from(trimmed));
        }
    }
    if let Some(rt_dir) = runtime_dir {
        launch_arguments.push(OsString::from("--runtime-dir"));
        launch_arguments.push(to_spawn_path(rt_dir).into_os_string());
    }
    launch_arguments
}

/// Resolves the SCM [`ServiceStartType`] written during `--install`.
///
/// Interactive/normal `--install` (`no_start = false`) configures `AutoStart`. When `--no-start`
/// is passed during an installer upgrade of a stopped service, an existing non-disabled start type
/// (such as `OnDemand`) is preserved instead of silently flipping a Manual service back to Auto.
pub(crate) fn resolve_windows_install_start_type(
    existing_start_type: Option<ServiceStartType>,
    no_start: bool,
) -> ServiceStartType {
    if !no_start {
        return ServiceStartType::AutoStart;
    }
    match existing_start_type {
        Some(ServiceStartType::OnDemand) => ServiceStartType::OnDemand,
        _ => ServiceStartType::AutoStart,
    }
}

/// Idempotently installs or upgrades `verve-service` in Windows SCM, stages the binary into
/// `%ProgramData%\Verve\service`, records the owner SID, configures failure recovery & firewall,
/// and (unless `no_start` is `true`) starts the service and verifies IPC readiness.
pub(crate) fn install_windows_service(
    ipc_endpoint: Option<String>,
    trusted_dirs: Vec<PathBuf>,
    allowed_sha256_hex: Vec<String>,
    runtime_dir: Option<PathBuf>,
    owner: Option<String>,
    no_start: bool,
) -> Result<(), CliError> {
    let current_exe = std::env::current_exe()?;
    let manager = WinServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?;

    // 1. If `verve-service` already exists, stop it before staging the new binary.
    //    Fail explicitly if the old service refuses to stop within the timeout so an upgrade never
    //    reports success while the old binary is still running.
    let existing = match manager.open_service(WINDOWS_SERVICE_NAME, ServiceAccess::ALL_ACCESS) {
        Ok(service) => {
            tracing::info!(
                service = WINDOWS_SERVICE_NAME,
                "existing service detected; stopping before upgrade/reconfigure"
            );
            if !stop_service_and_wait(&service, WINDOWS_SERVICE_NAME, SERVICE_STOP_POLL_TIMEOUT) {
                return Err(CliError::ServiceManager(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "existing Windows service '{WINDOWS_SERVICE_NAME}' did not stop within {}s; aborting upgrade so the old binary is not left running",
                        SERVICE_STOP_POLL_TIMEOUT.as_secs()
                    ),
                )));
            }
            Some(service)
        }
        Err(err) if is_service_not_found(&err) => None,
        Err(err) => return Err(CliError::WindowsService(err)),
    };

    // 2. Resolve the owner: explicit `--owner`, otherwise preserve the owner from the existing
    //    SCM command line, otherwise active console session user SID (when queryable, avoiding
    //    standard-user OTS UAC lockout), otherwise fall back to the installing process's user SID.
    let preserve_existing_allowlist = owner.is_none();
    let existing_config = existing.as_ref().and_then(|svc| svc.query_config().ok());
    let existing_command_line = existing_config
        .as_ref()
        .map(|cfg| cfg.executable_path.to_string_lossy().into_owned());
    let existing_start_type = existing_config.as_ref().map(|cfg| cfg.start_type);
    let console_user_sid = active_console_user_sid();
    let installer_user_sid = console_user_sid.or_else(|| current_process_user_sid().ok());
    let owner = resolve_windows_install_owner(
        owner,
        existing_command_line.as_deref(),
        installer_user_sid.as_deref(),
    );
    if owner.is_none() {
        tracing::warn!(
            "installing verve-service without an owner SID; only SYSTEM and elevated administrators will be able to use it"
        );
    }

    // 3. Stage service binary into protected `%ProgramData%\Verve\service\verve-service.exe`
    // and ensure protected logs & runtime directories have hardened SYSTEM+Admins DACLs.
    let staged_program = stage_service_binary(&current_exe)?;
    ensure_protected_dir(&windows_program_data_verve_dir().join("logs"))?;
    ensure_protected_dir(
        runtime_dir
            .as_deref()
            .unwrap_or(&windows_program_data_verve_dir().join("service-runtime")),
    )?;

    // Resolve effective `--trusted-dir` and `--allow-sha256` entries. During installer-driven
    // upgrades (when `--allow-sha256` is omitted), hash the newly extracted sibling `mihomo.exe`
    // if the install path is user-writable or previously used digest pinning, and preserve any
    // existing external custom trusted directories.
    let sibling_kernel_sha256 = if allowed_sha256_hex.is_empty() {
        current_exe
            .parent()
            .map(|dir| dir.join("mihomo.exe"))
            .filter(|path| path.is_file())
            .and_then(|path| crate::allowlist::compute_sha256_hex(&path).ok())
    } else {
        None
    };
    let (effective_trusted, effective_sha256) = resolve_windows_install_allowlist(
        trusted_dirs,
        allowed_sha256_hex,
        preserve_existing_allowlist,
        existing_command_line.as_deref(),
        current_exe.parent(),
        sibling_kernel_sha256.as_deref(),
    );

    let effective_endpoint = ipc_endpoint
        .clone()
        .unwrap_or_else(verve_protocol::default_service_endpoint);
    let launch_arguments = build_windows_service_launch_arguments(
        ipc_endpoint.as_deref(),
        &effective_trusted,
        &effective_sha256,
        runtime_dir.as_deref(),
        owner.as_deref(),
    );

    let service_info = ServiceInfo {
        name: OsString::from(WINDOWS_SERVICE_NAME),
        display_name: OsString::from(WINDOWS_SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: resolve_windows_install_start_type(existing_start_type, no_start),
        error_control: ServiceErrorControl::Normal,
        executable_path: staged_program,
        launch_arguments,
        dependencies: windows_service_dependencies(),
        account_name: None, // NT AUTHORITY\SYSTEM
        account_password: None,
    };

    let create = || {
        retry_while_marked_for_delete(
            SERVICE_CREATE_RETRY_ATTEMPTS,
            SERVICE_CREATE_RETRY_DELAY,
            || manager.create_service(&service_info, ServiceAccess::ALL_ACCESS),
        )
        .map_err(|err| {
            if is_service_marked_for_delete(&err) {
                CliError::ServiceManager(io::Error::other(format!(
                    "Windows service '{WINDOWS_SERVICE_NAME}' is still marked for deletion \
                     (ERROR_SERVICE_MARKED_FOR_DELETE / 1072). Close Services MMC (services.msc) \
                     or any process holding a handle to the service, or reboot Windows, and retry."
                )))
            } else {
                CliError::WindowsService(err)
            }
        })
    };
    let service = match existing {
        Some(svc) => match svc.change_config(&service_info) {
            Ok(()) => svc,
            // The old registration was deleted but not yet released: wait and recreate it.
            Err(err) if is_service_marked_for_delete(&err) => {
                drop(svc);
                create()?
            }
            Err(err) => return Err(CliError::WindowsService(err)),
        },
        None => create()?,
    };

    let _ = service.set_description(WINDOWS_SERVICE_DESCRIPTION);
    configure_service_recovery(&service);
    if let Err(err) = service.set_preshutdown_timeout(SERVICE_PRESHUTDOWN_TIMEOUT) {
        tracing::warn!(error = %err, "failed to set Windows service preshutdown timeout");
    }

    if no_start {
        tracing::info!(
            service = WINDOWS_SERVICE_NAME,
            endpoint = %effective_endpoint,
            "installed/upgraded Windows privileged service without starting (--no-start)"
        );
        return Ok(());
    }

    // Start the service, retrying if SCM transiently reports `ERROR_SERVICE_MARKED_FOR_DELETE`.
    // Do NOT ignore `ERROR_SERVICE_ALREADY_RUNNING`: we stopped the service above so an already
    // running error means an old binary is still alive.
    let start_result = retry_while_marked_for_delete(
        SERVICE_CREATE_RETRY_ATTEMPTS,
        SERVICE_CREATE_RETRY_DELAY,
        || service.start(&[] as &[&OsStr]),
    );
    if let Err(err) = start_result {
        if is_service_marked_for_delete(&err) {
            return Err(CliError::ServiceManager(io::Error::other(format!(
                "failed to start '{WINDOWS_SERVICE_NAME}' because it is marked for deletion \
                 (ERROR_SERVICE_MARKED_FOR_DELETE / 1072). Close Services MMC (services.msc) or \
                 reboot Windows and retry."
            ))));
        }
        if is_service_already_running(&err) {
            return Err(CliError::ServiceManager(io::Error::other(format!(
                "Windows service '{WINDOWS_SERVICE_NAME}' is still running an older instance \
                 (ERROR_SERVICE_ALREADY_RUNNING / 1056) after upgrade stop; stop the service \
                 manually and retry."
            ))));
        }
        return Err(CliError::WindowsService(err));
    }

    wait_for_service_ipc_ready(&effective_endpoint, SERVICE_READY_POLL_TIMEOUT)?;
    tracing::info!(
        service = WINDOWS_SERVICE_NAME,
        endpoint = %effective_endpoint,
        "installed and verified Windows privileged service"
    );
    Ok(())
}

/// SCM service dependencies declared for `verve-service` on Windows.
///
/// Depending on `nsi` (Network Store Interface) guarantees the Windows IP stack is initialized
/// before `verve-service` starts on cold boot without blocking on DHCP lease acquisition.
fn windows_service_dependencies() -> Vec<ServiceDependency> {
    vec![ServiceDependency::Service(OsString::from("nsi"))]
}

/// Stops and uninstalls `verve-service` and removes its firewall rule.
pub(crate) fn uninstall_windows_service() -> Result<(), CliError> {
    let manager = WinServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;

    remove_mihomo_firewall_rule();

    match manager.open_service(
        WINDOWS_SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ) {
        Ok(service) => {
            stop_service_and_wait(&service, WINDOWS_SERVICE_NAME, SERVICE_STOP_POLL_TIMEOUT);
            service.delete()?;
            tracing::info!(
                service = WINDOWS_SERVICE_NAME,
                "uninstalled Windows service"
            );
            Ok(())
        }
        Err(err) if is_service_not_found(&err) => {
            tracing::info!(
                service = WINDOWS_SERVICE_NAME,
                "Windows service already absent; uninstall succeeded idempotently"
            );
            Ok(())
        }
        Err(err) => Err(CliError::WindowsService(err)),
    }
}

struct WindowsServiceLaunchConfig {
    endpoint: String,
    policy: SecurityPolicy,
    runtime_dir: Option<PathBuf>,
}

static WINDOWS_SERVICE_CONFIG: OnceLock<StdMutex<Option<WindowsServiceLaunchConfig>>> =
    OnceLock::new();

define_windows_service!(ffi_service_main, windows_service_main);

/// Dispatches `verve-service` under the Windows Service Control Manager (SCM).
pub(crate) fn run_windows_service(
    endpoint: String,
    policy: SecurityPolicy,
    runtime_dir: Option<PathBuf>,
) -> Result<(), CliError> {
    let slot = WINDOWS_SERVICE_CONFIG.get_or_init(|| StdMutex::new(None));
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(WindowsServiceLaunchConfig {
        endpoint,
        policy,
        runtime_dir,
    });
    service_dispatcher::start(WINDOWS_SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn windows_service_main(_arguments: Vec<OsString>) {
    if let Err(err) = run_service_inner() {
        tracing::error!(error = %err, "Windows service exited with error");
    }
}

fn set_status_best_effort(
    handle: ServiceStatusHandle,
    state: ServiceState,
    controls: ServiceControlAccept,
    exit_code: ServiceExitCode,
    checkpoint: u32,
    wait_hint: Duration,
) -> Result<(), windows_service::Error> {
    handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: controls,
        exit_code,
        checkpoint,
        wait_hint,
        process_id: None,
    })
}

fn run_service_inner() -> Result<(), CliError> {
    let launch = WINDOWS_SERVICE_CONFIG
        .get()
        .and_then(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).take())
        .unwrap_or_else(|| WindowsServiceLaunchConfig {
            endpoint: verve_protocol::default_service_endpoint(),
            policy: SecurityPolicy::default(),
            runtime_dir: None,
        });

    let shutdown = ShutdownSignal::new();
    let handler_shutdown = shutdown.clone();
    let handle_slot: Arc<StdMutex<Option<ServiceStatusHandle>>> = Arc::new(StdMutex::new(None));
    let handler_slot = Arc::clone(&handle_slot);
    let stop_checkpoint = Arc::new(AtomicU32::new(1));
    let handler_checkpoint = Arc::clone(&stop_checkpoint);

    let status_handle =
        service_control_handler::register(WINDOWS_SERVICE_NAME, move |control_event| {
            match control_event {
                // `Preshutdown` arrives at OS shutdown before network/session teardown (the SCM
                // waits up to the configured preshutdown timeout), giving Mihomo time to remove
                // Wintun routes and restore DNS. `Shutdown` is kept for older registrations.
                ServiceControl::Stop | ServiceControl::Preshutdown | ServiceControl::Shutdown => {
                    if let Some(handle) = *handler_slot.lock().unwrap_or_else(|p| p.into_inner()) {
                        let cp = handler_checkpoint.fetch_add(1, Ordering::Relaxed);
                        let _ = set_status_best_effort(
                            handle,
                            ServiceState::StopPending,
                            ServiceControlAccept::empty(),
                            ServiceExitCode::Win32(0),
                            cp,
                            SERVICE_STOP_WAIT_HINT,
                        );
                    }
                    handler_shutdown.trigger();
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::PowerEvent(param) => {
                    tracing::debug!(?param, "Windows SCM power event received by verve-service");
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        })?;

    *handle_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(status_handle);

    // Report StartPending BEFORE creating Tokio runtime or binding the Named Pipe.
    set_status_best_effort(
        status_handle,
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
        1,
        Duration::from_secs(10),
    )?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let server_result = rt.block_on(async move {
        let mut sup = ServiceSupervisor::with_runtime_dir(launch.policy, launch.runtime_dir);
        tracing::info!(
            endpoint = %launch.endpoint,
            runtime_dir = %sup.runtime_dir().display(),
            "starting Windows SCM verve-service IPC server"
        );
        sup.cleanup_orphaned_kernel();
        let supervisor = Arc::new(Mutex::new(sup));

        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_handle = status_handle;
        let ready_watcher = tokio::spawn(async move {
            if ready_rx.await.is_ok()
                && let Err(err) = set_status_best_effort(
                    ready_handle,
                    ServiceState::Running,
                    ServiceControlAccept::STOP
                        | ServiceControlAccept::PRESHUTDOWN
                        | ServiceControlAccept::POWER_EVENT,
                    ServiceExitCode::Win32(0),
                    0,
                    Duration::default(),
                )
            {
                tracing::error!(error = %err, "failed to report ServiceState::Running to SCM");
            }
        });

        let res = run_ipc_server_with_ready(
            &launch.endpoint,
            Arc::clone(&supervisor),
            shutdown,
            Some(ready_tx),
        )
        .await;

        let _ = ready_watcher.await;

        // Keep incrementing `StopPending` checkpoint every 2 seconds while awaiting
        // `supervisor.lock()` and graceful kernel shutdown so SCM never treats the service as
        // hung if an in-flight `StageRuntime` briefly holds the supervisor mutex.
        let stop_done = Arc::new(AtomicBool::new(false));
        let hb_done = Arc::clone(&stop_done);
        let hb_checkpoint = Arc::clone(&stop_checkpoint);
        let hb_handle = status_handle;
        let stop_heartbeat = std::thread::spawn(move || {
            while !hb_done.load(Ordering::SeqCst) {
                let cp = hb_checkpoint.fetch_add(1, Ordering::Relaxed);
                let _ = set_status_best_effort(
                    hb_handle,
                    ServiceState::StopPending,
                    ServiceControlAccept::empty(),
                    ServiceExitCode::Win32(0),
                    cp,
                    SERVICE_STOP_WAIT_HINT,
                );
                for _ in 0..20 {
                    if hb_done.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });

        supervisor.lock().await.shutdown().await;
        stop_done.store(true, Ordering::SeqCst);
        let _ = stop_heartbeat.join();
        res
    });

    let exit_code = if server_result.is_ok() {
        ServiceExitCode::Win32(0)
    } else {
        ServiceExitCode::ServiceSpecific(1)
    };

    set_status_best_effort(
        status_handle,
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        exit_code,
        0,
        Duration::default(),
    )?;

    server_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_creation_retries_only_while_marked_for_delete() {
        let marked = || {
            windows_service::Error::Winapi(io::Error::from_raw_os_error(
                ERROR_SERVICE_MARKED_FOR_DELETE as i32,
            ))
        };
        let mut calls = 0;
        let result = retry_while_marked_for_delete(5, Duration::ZERO, || {
            calls += 1;
            if calls < 3 { Err(marked()) } else { Ok(calls) }
        });
        assert_eq!(result.unwrap(), 3);

        let mut calls = 0;
        let result: Result<(), _> = retry_while_marked_for_delete(4, Duration::ZERO, || {
            calls += 1;
            Err(marked())
        });
        assert!(result.is_err_and(|err| is_service_marked_for_delete(&err)));
        assert_eq!(calls, 4, "gives up after the configured attempts");

        let mut calls = 0;
        let result: Result<(), _> = retry_while_marked_for_delete(4, Duration::ZERO, || {
            calls += 1;
            Err(windows_service::Error::Winapi(
                io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32),
            ))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1, "other errors are not retried");
    }

    #[test]
    fn checked_segments_for_temp_paths_stop_below_the_temp_directory() {
        let temp = std::env::temp_dir();
        let nested = temp.join("verve-segments-test").join("kernel");
        let segments = collect_checked_dir_segments(&nested);
        assert_eq!(
            segments,
            vec![temp.join("verve-segments-test"), nested.clone()],
            "only segments strictly below %TEMP% may be hardened"
        );
        let temp_trimmed = normalize_windows_path(&temp)
            .trim_end_matches('\\')
            .to_owned();
        for segment in &segments {
            assert!(normalize_windows_path(segment).starts_with(&temp_trimmed));
            assert_ne!(normalize_windows_path(segment), temp_trimmed);
        }
    }

    #[test]
    fn displaced_sibling_path_preserves_original_extension_for_non_exe_files() {
        let metadb = Path::new(r"C:\ProgramData\Verve\service-runtime\geoip.metadb");
        assert_eq!(
            displaced_sibling_path(metadb, 12345),
            PathBuf::from(r"C:\ProgramData\Verve\service-runtime\geoip.metadb.12345.displaced")
        );
        let exe = Path::new(r"C:\ProgramData\Verve\service\verve-service.exe");
        assert_eq!(
            displaced_sibling_path(exe, 999),
            PathBuf::from(r"C:\ProgramData\Verve\service\verve-service.exe.999.displaced")
        );
    }

    #[test]
    fn system_netsh_path_points_under_system32() {
        let netsh = system_netsh_path();
        let lower = normalize_windows_path(&netsh);
        assert!(lower.ends_with(r"\system32\netsh.exe"), "{lower}");
    }

    #[test]
    fn windows_service_declares_nsi_dependency() {
        assert_eq!(
            windows_service_dependencies(),
            vec![ServiceDependency::Service(OsString::from("nsi"))]
        );
    }

    #[test]
    fn protected_windows_install_whitelist_matches_verve_core() {
        if let Ok(pf) = std::env::var("ProgramFiles") {
            let normal = PathBuf::from(&pf).join("Verve").join("mihomo.exe");
            let verbatim = PathBuf::from(format!(r"\\?\{}", normal.display()));
            assert!(!is_unprivileged_user_writable_path(&normal));
            assert!(!is_unprivileged_user_writable_path(&verbatim));
        }
        if let Ok(pd) = std::env::var("ProgramData") {
            let pd_verve = PathBuf::from(&pd)
                .join("Verve")
                .join("service-runtime")
                .join("kernel")
                .join("mihomo.exe");
            let pd_other = PathBuf::from(&pd).join("OtherApp").join("mihomo.exe");
            assert!(!is_unprivileged_user_writable_path(&pd_verve));
            assert!(
                is_unprivileged_user_writable_path(&pd_other),
                "only %ProgramData%\\Verve is protected, not arbitrary ProgramData subdirectories"
            );
        }
        // Custom non-system drives and portable paths must consistently require --allow-sha256.
        assert!(is_unprivileged_user_writable_path(Path::new(
            r"D:\Apps\Verve\mihomo.exe"
        )));
        assert!(is_unprivileged_user_writable_path(Path::new(
            r"D:\Program Files\Verve\mihomo.exe"
        )));
        assert!(is_unprivileged_user_writable_path(
            &std::env::temp_dir()
                .join("verve-portable")
                .join("mihomo.exe")
        ));
    }

    #[test]
    fn windows_install_start_type_respects_no_start_for_on_demand_services() {
        assert_eq!(
            resolve_windows_install_start_type(None, false),
            ServiceStartType::AutoStart
        );
        assert_eq!(
            resolve_windows_install_start_type(Some(ServiceStartType::OnDemand), false),
            ServiceStartType::AutoStart
        );
        assert_eq!(
            resolve_windows_install_start_type(Some(ServiceStartType::OnDemand), true),
            ServiceStartType::OnDemand
        );
        assert_eq!(
            resolve_windows_install_start_type(Some(ServiceStartType::AutoStart), true),
            ServiceStartType::AutoStart
        );
        assert_eq!(
            resolve_windows_install_start_type(None, true),
            ServiceStartType::AutoStart
        );
    }
}
