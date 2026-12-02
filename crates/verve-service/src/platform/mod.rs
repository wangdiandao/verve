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
