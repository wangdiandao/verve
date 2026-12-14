//! Linux/Unix process supervision, socket ACLs, `SO_PEERCRED` checks, and path safety.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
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

/// Default root-owned directory where `--install` copies `verve-service` and its install metadata.
pub(crate) fn default_service_install_dir() -> PathBuf {
    // SAFETY: `geteuid()` is always safe to call.
    if unsafe { libc::geteuid() } == 0 {
        PathBuf::from("/usr/local/libexec/verve")
    } else {
        std::env::temp_dir().join(format!("verve-service-bin-{}", unsafe { libc::geteuid() }))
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

/// Rejects any symbolic link along `dir` or its checked ancestor segments below system mount
/// prefixes (`/`, `/var`, `/var/lib`, `/var/run`, `/run`, `/tmp`, `/usr`, `/usr/local`).
fn reject_symlink_ancestry(dir: &Path) -> io::Result<()> {
    const SYSTEM_ANCHORS: &[&str] = &[
        "/",
        "/var",
        "/var/lib",
        "/var/run",
        "/run",
        "/tmp",
        "/var/tmp",
        "/usr",
        "/usr/local",
        "/usr/local/libexec",
    ];
    let mut cur = Some(dir);
    while let Some(p) = cur {
        let s = p.to_string_lossy();
        if SYSTEM_ANCHORS.iter().any(|anchor| *anchor == s) {
            break;
        }
        if is_reparse_or_symlink(p) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to use directory '{}' because '{}' is a symbolic link",
                    dir.display(),
                    p.display()
                ),
            ));
        }
        cur = p.parent();
    }
    Ok(())
}

/// Ensures `dir` exists as a non-symlink directory (verifying parent ancestry) with restricted
/// permissions (`0o750`).
pub(crate) fn ensure_protected_dir(dir: &Path) -> io::Result<()> {
    reject_symlink_ancestry(dir)?;
    std::fs::create_dir_all(dir)?;
    reject_symlink_ancestry(dir)?;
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

/// Grants the recorded `--owner` user `connect(2)` access to Mihomo's `-ext-ctl-unix` socket
/// created by the root kernel under `umask(0o077)`.
///
/// Verifies `socket_path` is a real Unix socket (never following symlinks), `chown`s it to
/// `owner_uid` when running as root, and enforces `0o600` permissions so strictly root and the
/// owner can connect. Returns `Ok(true)` once applied, or `Ok(false)` if the socket does not
/// exist yet.
pub(crate) fn grant_unix_kernel_socket_access(
    socket_path: &Path,
    owner: Option<&str>,
) -> io::Result<bool> {
    let meta = match std::fs::symlink_metadata(socket_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to adjust permissions on non-socket path '{}'",
                socket_path.display()
            ),
        ));
    }

    let owner_uid = owner.and_then(|raw| raw.trim().parse::<u32>().ok());
    apply_unix_socket_permissions(socket_path, owner_uid)?;
    Ok(true)
}

/// Terminates the isolated kernel process group on Linux/Unix.
pub(crate) fn terminate_process_group(pgid: i32, signal: i32) {
    // SAFETY: Sending a signal to the child's own process group `-pgid` is safe.
    unsafe {
        let _ = libc::kill(-pgid, signal);
    }
}

/// Captures the Linux `/proc/<pid>/stat` process start time (field 22, clock ticks since boot)
/// to protect orphan cleanup against PID reuse.
pub(crate) fn current_process_creation_time(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after_comm = stat.rsplit_once(')')?.1;
        // Field 3 (`state`) is index 0 after `) `; field 22 (`starttime`) is index 19.
        after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Verifies `/proc/<pid>/exe` (and optional creation time) matches `expected_exe` before
/// terminating an orphaned kernel process.
pub(crate) fn terminate_verified_orphan(
    pid: u32,
    expected_exe: &str,
    expected_creation_time: Option<u64>,
) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(expected_ts) = expected_creation_time
            && current_process_creation_time(pid) != Some(expected_ts)
        {
            return false;
        }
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
    {
        let _ = (expected_exe, expected_creation_time);
    }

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
