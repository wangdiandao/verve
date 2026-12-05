//! Linux/Unix process supervision, socket ACLs, `SO_PEERCRED` checks, and path safety.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tokio::process::Command;

/// Traditional Linux `nobody` UID.
const LINUX_NOBODY_UID: u32 = 65_534;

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

/// Configures Linux anti-orphan child process safeguards: `umask(077)` so files and sockets the
/// root kernel creates are private, `setpgid(0, 0)`, and `PR_SET_PDEATHSIG(SIGTERM)` with a
/// re-check that the service did not exit before the death signal was armed.
///
/// `PR_SET_PDEATHSIG` is tied to the forking *thread*; the kernel is spawned from a Tokio worker
/// thread that lives as long as the runtime, never from a transient `spawn_blocking` thread.
pub(crate) fn configure_kernel_command(cmd: &mut Command, _owner: Option<&str>) {
    #[cfg(target_os = "linux")]
    let parent = libc::pid_t::try_from(std::process::id()).unwrap_or(0);
    // SAFETY: the closure runs between fork and exec and only calls async-signal-safe libc
    // functions (`umask`, `setpgid`, `prctl`, `getppid`) without allocating.
    unsafe {
        cmd.pre_exec(move || {
            libc::umask(0o077);
            let _ = libc::setpgid(0, 0);
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The service exited before the death signal was armed: do not run orphaned.
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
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

/// Applies owner-only socket permissions for `verve-service` on Linux/Unix.
///
/// The socket is `0o600`; when running as root with a recorded owner uid it is `chown`ed to that
/// owner so exactly root and the owner can `connect(2)`.
pub(crate) fn apply_unix_socket_permissions(path: &Path, owner_uid: Option<u32>) -> io::Result<()> {
    // SAFETY: `geteuid()` is always safe to call.
    let euid = unsafe { libc::geteuid() };
    if euid == 0
        && let Some(uid) = owner_uid
    {
        chown_to_owner(path, uid)?;
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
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

fn chown_to_owner(path: &Path, uid: u32) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "socket path contains NUL"))?;
    // SAFETY: `c_path` is a valid NUL-terminated path; gid `-1` keeps the current group.
    if unsafe { libc::chown(c_path.as_ptr(), uid, libc::gid_t::MAX) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Evaluates whether a connected Linux/Unix socket peer (`SO_PEERCRED`) is authorized: root, the
/// server's own uid, or the owner uid recorded at install time.
pub(crate) fn is_unix_peer_authorized(
    server_euid: u32,
    owner_uid: Option<u32>,
    peer_uid: u32,
) -> bool {
    if peer_uid == LINUX_NOBODY_UID || peer_uid == u32::MAX - 1 {
        return false;
    }
    peer_uid == 0 || peer_uid == server_euid || owner_uid == Some(peer_uid)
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
