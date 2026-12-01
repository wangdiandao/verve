//! Linux/Unix process supervision, socket ACLs, `SO_PEERCRED` checks, and path safety.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::process::Command;

/// Traditional Linux `nobody` UID.
const LINUX_NOBODY_UID: u32 = 65_534;

/// Minimum interactive desktop user UID on standard Linux distributions (`UID_MIN`).
const LINUX_MIN_INTERACTIVE_UID: u32 = 1_000;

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

/// Applies socket permissions for `verve-service` on Linux/Unix.
///
/// When running as root (`euid == 0`), attempts `0o660` if the dedicated `verve` group owns the
/// socket, or falls back to `0o666` so unprivileged interactive desktop users can connect and be
/// authenticated by `SO_PEERCRED`. When running unprivileged, keeps `0o660`.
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
///
/// - Always rejects `nobody` (`65534`) and `u32::MAX - 1`.
/// - Always permits `root` (`0`) and the service's own `euid`.
/// - When running as `root` (`server_euid == 0`), permits regular interactive desktop users
///   (`uid >= 1000`, excluding `nobody`) while rejecting low-UID system daemon accounts (`1..1000`).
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
