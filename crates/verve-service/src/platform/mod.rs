//! OS-specific platform implementations for `verve-service`.

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(target_os = "macos")]
pub(crate) mod macos;

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod linux;

#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(target_os = "macos")]
pub(crate) use macos::*;

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use linux::*;

/// Fixed system `PATH` given to the kernel on Unix platforms.
#[cfg(unix)]
pub(crate) const UNIX_KERNEL_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Returns the minimal environment passed to the privileged kernel on Unix platforms.
///
/// The caller clears the inherited environment first; only a fixed system `PATH` (Mihomo may
/// invoke `ip` / `iptables` / `nft` for auto-route) and a service-private `TMPDIR` are set, so
/// override variables such as `SAFE_PATHS` or `CLASH_*` never reach the kernel.
#[cfg(unix)]
pub(crate) fn kernel_environment(
    tmp_dir: &std::path::Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vec![
        ("PATH".into(), UNIX_KERNEL_PATH.into()),
        ("TMPDIR".into(), tmp_dir.as_os_str().to_owned()),
    ]
}
