//! macOS-specific process supervision, Unix socket ACLs, peer credential checks, and path safety.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::process::Command;

/// `nobody` UID on macOS (`(uid_t)-2`).
const MACOS_NOBODY_UID: u32 = u32::MAX - 1;

/// Minimum interactive desktop user UID on macOS (`dscl` allocates local accounts starting at 501;
/// 500 is also reserved for early accounts).
const MACOS_MIN_INTERACTIVE_UID: u32 = 500;

/// Configures macOS process-group isolation (`setpgid(0, 0)`) so kernel descendants can be
/// terminated together on stop or daemon shutdown.
pub(crate) fn configure_kernel_command(cmd: &mut Command) {
    // SAFETY: `setpgid(0, 0)` is async-signal-safe and isolates the child in its own process group.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Terminates the isolated kernel process group on macOS.
pub(crate) fn terminate_process_group(pgid: i32, signal: i32) {
    // SAFETY: Sending a signal to the child's own process group `-pgid` is safe.
    unsafe {
        let _ = libc::kill(-pgid, signal);
    }
}

/// Applies socket permissions for `verve-service` on macOS.
///
/// When running as root (`euid == 0`), sets `0o666` (or `0o660` if group-restricted) so
/// unprivileged desktop GUI sessions (`uid >= 500`) can reach the `LOCAL_PEERCRED` gate
/// instead of being locked out at `connect(2)`. When running unprivileged, keeps `0o660`.
pub(crate) fn apply_unix_socket_permissions(path: &Path) -> io::Result<()> {
    // SAFETY: `geteuid()` is always safe to call.
    let euid = unsafe { libc::geteuid() };
    let mode = if euid == 0 { 0o666 } else { 0o660 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Evaluates whether a connected macOS Unix socket peer (`LOCAL_PEERCRED`) is authorized.
///
/// - Rejects `nobody` (`4294967294`) and `65534`.
/// - Always permits `root` (`0`) and the service's own `euid`.
/// - When running as `root` (`server_euid == 0`), permits local interactive desktop users
///   (`uid >= 500`) while rejecting low-UID system daemons (`1..500`).
pub(crate) fn is_unix_peer_authorized(server_euid: u32, peer_uid: u32) -> bool {
    if peer_uid == MACOS_NOBODY_UID || peer_uid == 65_534 {
        return false;
    }
    if peer_uid == 0 || peer_uid == server_euid {
        return true;
    }
    server_euid == 0 && peer_uid >= MACOS_MIN_INTERACTIVE_UID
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
