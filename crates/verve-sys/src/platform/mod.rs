//! Single compile-time OS dispatch layer for `verve-sys`.

#[cfg(target_os = "windows")]
pub(crate) mod windows;

#[cfg(target_os = "macos")]
pub(crate) mod macos;

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod linux;

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) mod tray_icon_shared;

#[cfg(target_os = "windows")]
pub(crate) use windows::*;

#[cfg(target_os = "macos")]
pub(crate) use macos::*;

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use linux::*;
