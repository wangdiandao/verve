//! Linux/Unix process supervision, socket ACLs, `SO_PEERCRED` checks, and path safety.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tokio::process::Command;

/// Traditional Linux `nobody` UID.
const LINUX_NOBODY_UID: u32 = 65_534;

/// Minimum interactive desktop user UID on standard Linux distributions (`UID_MIN`).
const LINUX_MIN_INTERACTIVE_UID: u32 = 1_000;

/// Default service-private runtime directory on Linux.
pub(crate) fn default_service_runtime_dir() -> PathBuf {
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from("/var/lib/verve/runtime")
    } else {
        std::env::temp_dir().join(format!("verve-service-runtime-{}", unsafe {
            libc::geteuid()
        }))
    }
}

/// Default persistent log file path for `verve-service` on Linux.
pub(crate) fn default_service_log_path() -> PathBuf {
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from("/var/log/verve-service.log")
    } else {
        std::env::temp_dir().join("verve-service.log")
    }
}

/// Returns `true` if `path` is a symbolic link.
pub(crate) fn is_reparse_or_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Ensures `dir` exists as a non-symlink directory with restricted permissions (`0o750`).
pub(crate) fn ensure_protected_dir(dir: &Path) -> io::Result<()> {
    if is_reparse_or_symlink(dir) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to use symlink directory '{}'", dir.display()),
        ));
    }
    std::fs::create_dir_all(dir)?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750));
    Ok(())
}

/// Configures Linux anti-orphan child process safeguards (`setpgid(0, 0)` + `PR_SET_PDEATHSIG`).
pub(crate) fn configure_kernel_command(cmd: &mut Command) {
    // SAFETY: `setpgid` and `prctl(PR_SET_PDEATHSIG, SIGTERM)` are async-signal-safe and ensure
    // the kernel child receives SIGTERM immediately if `verve-service` terminates unexpectedly.
    unsafe {
        cmd.pre_exec(|| {
            let _ = libc::setpgid(0, 0);
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Terminates the isolated kernel process group on Linux/Unix.
pub(crate) fn terminate_process_group(pgid: i32, signal: i32) {
    // SAFETY: Sending a signal to the child's own process group `-pgid` is safe.
    unsafe {
        let _ = libc::kill(-pgid, signal);
    }
}

/// Captures an optional OS-specific process creation token for orphan verification.
pub(crate) fn current_process_creation_time(_pid: u32) -> Option<u64> {
    None
}

/// Verifies `/proc/<pid>/exe` matches `expected_exe` before terminating an orphaned kernel process.
pub(crate) fn terminate_verified_orphan(
    pid: u32,
    expected_exe: &str,
    _expected_creation_time: Option<u64>,
) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_exe = format!("/proc/{pid}/exe");
        let Ok(actual) = std::fs::read_link(&proc_exe) else {
            return false;
        };
        let actual_str = actual.to_string_lossy();
        let cleaned = actual_str.trim_end_matches(" (deleted)");
        let matches_direct = cleaned == expected_exe;
        let matches_canon = matches!(
            (std::fs::canonicalize(cleaned), std::fs::canonicalize(expected_exe)),
            (Ok(a), Ok(b)) if a == b
        );
        if !matches_direct && !matches_canon {
            return false;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = expected_exe;

    // SAFETY: Send SIGTERM then SIGKILL after bounded wait.
    unsafe {
        if libc::kill(raw_pid, libc::SIGTERM) != 0 {
            return false;
        }
    }
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if unsafe { libc::kill(raw_pid, 0) } != 0 {
            return true;
        }
    }
    unsafe {
        let _ = libc::kill(raw_pid, libc::SIGKILL);
    }
    true
}

/// Applies socket permissions for `verve-service` on Linux/Unix.
pub(crate) fn apply_unix_socket_permissions(path: &Path) -> io::Result<()> {
    // SAFETY: `geteuid()` is always safe to call.
    let euid = unsafe { libc::geteuid() };
    let mode = if euid == 0 {
        if try_chgrp_verve(path) { 0o660 } else { 0o666 }
    } else {
        0o660
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Sets a restrictive process umask (`0o077`) before binding a Unix socket, returning the old mask.
pub(crate) fn set_restrictive_umask() -> libc::mode_t {
    // SAFETY: `umask` is always safe to call.
    unsafe { libc::umask(0o077) }
}

/// Restores a previously saved umask.
pub(crate) fn restore_umask(prev: libc::mode_t) {
    // SAFETY: `umask` is always safe to call.
    unsafe {
        libc::umask(prev);
    }
}

fn try_chgrp_verve(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(group_name) = CString::new("verve") else {
        return false;
    };
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `getgrnam` is called with a valid NUL-terminated static group name.
    let gr = unsafe { libc::getgrnam(group_name.as_ptr()) };
    if gr.is_null() {
        return false;
    }
    // SAFETY: `gr` was checked non-null; `chown` with uid = -1 preserves owner and updates gid.
    let gid = unsafe { (*gr).gr_gid };
    unsafe { libc::chown(c_path.as_ptr(), libc::uid_t::MAX, gid) == 0 }
}

/// Evaluates whether a connected Linux/Unix socket peer (`SO_PEERCRED`) is authorized.
pub(crate) fn is_unix_peer_authorized(server_euid: u32, peer_uid: u32) -> bool {
    if peer_uid == LINUX_NOBODY_UID || peer_uid == u32::MAX - 1 {
        return false;
    }
    if peer_uid == 0 || peer_uid == server_euid {
        return true;
    }
    server_euid == 0 && peer_uid >= LINUX_MIN_INTERACTIVE_UID
}

/// Returns `true` when `canon_path` lies inside a user-writable Unix location (`/tmp`, `/var/tmp`,
/// `/dev/shm`, `/home/`, or `$HOME`).
pub(crate) fn is_unprivileged_user_writable_path(canon_path: &Path) -> bool {
    let raw = canon_path.to_string_lossy();
    if raw.starts_with("/tmp/")
        || raw.starts_with("/var/tmp/")
        || raw.starts_with("/dev/shm/")
        || raw.starts_with("/home/")
    {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
        && canon_path.starts_with(Path::new(&home))
    {
        return true;
    }
    false
}
