//! macOS-specific process supervision, Unix socket ACLs, peer credential checks, and path safety.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::process::Command;

/// `nobody` UID on macOS (`(uid_t)-2`).
const MACOS_NOBODY_UID: u32 = u32::MAX - 1;

/// Default service-private runtime directory on macOS.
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

/// Default persistent log file path for `verve-service` on macOS.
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
/// prefixes (`/`, `/var`, `/private`, `/private/var`, `/tmp`, `/private/tmp`, `/usr`, `/usr/local`).
fn reject_symlink_ancestry(dir: &Path) -> io::Result<()> {
    const SYSTEM_ANCHORS: &[&str] = &[
        "/",
        "/var",
        "/var/lib",
        "/var/run",
        "/private",
        "/private/var",
        "/private/var/lib",
        "/private/var/run",
        "/tmp",
        "/private/tmp",
        "/var/tmp",
        "/private/var/tmp",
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

/// Configures macOS process-group isolation (`setpgid(0, 0)`) so kernel descendants can be
/// terminated together on stop or daemon shutdown.
pub(crate) fn configure_kernel_command(cmd: &mut Command, _owner: Option<&str>) {
    // SAFETY: `umask` and `setpgid(0, 0)` are async-signal-safe; the child gets a private umask
    // (files and sockets the root kernel creates are `0600`) and its own process group.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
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

/// Terminates the isolated kernel process group on macOS.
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

/// Queries the executable path of a live macOS process via `proc_pidpath`, falling back to `ps`.
fn query_macos_process_exe(pid: i32) -> Option<String> {
    unsafe extern "C" {
        fn proc_pidpath(
            pid: libc::c_int,
            buffer: *mut libc::c_void,
            buffersize: u32,
        ) -> libc::c_int;
    }

    // `PROC_PIDPATHINFO_MAXSIZE` on macOS is 4 * MAXPATHLEN (4096 bytes).
    let mut buf = vec![0u8; 4096];
    // SAFETY: `buf` is a valid writable buffer of length `buf.len()`.
    let len = unsafe {
        proc_pidpath(
            pid,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            u32::try_from(buf.len()).unwrap_or(4096),
        )
    };
    if len > 0 {
        let slice = &buf[..usize::try_from(len).unwrap_or(0)];
        let path = String::from_utf8_lossy(slice).trim().to_owned();
        if !path.is_empty() {
            return Some(path);
        }
    }

    // Fallback to `ps -p <pid> -o command=` (avoids `comm=` truncation on long paths).
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let cmdline = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    cmdline.split_whitespace().next().map(str::to_owned)
}

fn macos_exe_matches(actual_exe: &str, expected_exe: &str) -> bool {
    if actual_exe.is_empty() || expected_exe.is_empty() {
        return false;
    }
    if actual_exe == expected_exe {
        return true;
    }
    let actual_canon = std::fs::canonicalize(actual_exe).ok();
    let expected_canon = std::fs::canonicalize(expected_exe).ok();
    match (actual_canon, expected_canon) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Verifies `pid` still resolves to `expected_exe` via `proc_pidpath`/`ps` (fail-closed) before
/// terminating an orphaned kernel process.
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
    let Some(actual_exe) = query_macos_process_exe(raw_pid) else {
        tracing::info!(
            pid,
            expected = expected_exe,
            "skipping orphan termination: unable to verify macOS process executable path"
        );
        return false;
    };
    if !macos_exe_matches(&actual_exe, expected_exe) {
        tracing::info!(
            pid,
            actual = %actual_exe,
            expected = expected_exe,
            "skipping orphan termination because PID was reused by another executable"
        );
        return false;
    }

    // SAFETY: Verified live process matching `expected_exe`; send SIGTERM then SIGKILL if needed.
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

/// Applies owner-only socket permissions for `verve-service` on macOS.
///
/// The socket is `0o600`; when running as root with a recorded owner uid it is `chown`ed to that
/// owner so exactly root and the owner can `connect(2)`.
pub(crate) fn apply_unix_socket_permissions(path: &Path, owner_uid: Option<u32>) -> io::Result<()> {
    // SAFETY: `geteuid()` is always safe to call.
    let euid = unsafe { libc::geteuid() };
    if euid == 0
        && let Some(uid) = owner_uid
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "socket path contains NUL"))?;
        // SAFETY: `c_path` is a valid NUL-terminated path; gid `-1` keeps the current group.
        if unsafe { libc::chown(c_path.as_ptr(), uid, libc::gid_t::MAX) } != 0 {
            return Err(io::Error::last_os_error());
        }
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

/// Evaluates whether a connected macOS Unix socket peer (`LOCAL_PEERCRED`) is authorized.
///
/// Admits root, the server's own uid, or the owner uid recorded at install time.
pub(crate) fn is_unix_peer_authorized(
    server_euid: u32,
    owner_uid: Option<u32>,
    peer_uid: u32,
) -> bool {
    if peer_uid == MACOS_NOBODY_UID || peer_uid == 65_534 {
        return false;
    }
    peer_uid == 0 || peer_uid == server_euid || owner_uid == Some(peer_uid)
}

/// Returns `true` when `canon_path` lies inside a user-writable macOS location (`/tmp`,
/// `/private/tmp`, `/var/tmp`, `/private/var/tmp`, `/Users/`, or `$HOME`).
pub(crate) fn is_unprivileged_user_writable_path(canon_path: &Path) -> bool {
    let raw = canon_path.to_string_lossy();
    if raw.starts_with("/tmp/")
        || raw.starts_with("/private/tmp/")
        || raw.starts_with("/var/tmp/")
        || raw.starts_with("/private/var/tmp/")
        || raw.starts_with("/Users/")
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
