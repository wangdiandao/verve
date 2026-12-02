//! macOS global hotkey manager stub (reserved for Carbon/CGEventTap integration).

use std::collections::BTreeMap;

use crate::hotkey::{
    HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
    HotkeySyncReport,
};
use crate::{OsEventBus, SysError};

const UNSUPPORTED_MESSAGE: &str = "global hotkeys are currently only supported on Windows";

/// No-op global hotkey manager stub for macOS.
#[derive(Debug, Default)]
pub struct GlobalHotkeyManager;

impl GlobalHotkeyManager {
    /// Returns `false` on macOS until native Carbon/CGEventTap bindings are added.
    pub const fn is_supported() -> bool {
        false
    }

    /// Creates a no-op hotkey manager stub.
    pub fn new(_bus: OsEventBus) -> Result<Self, SysError> {
        Ok(Self)
    }

    /// Reports [`HotkeyRegistrationFailureKind::UnsupportedPlatform`] for every requested binding.
    pub fn sync_bindings(
        &self,
        bindings: &BTreeMap<HotkeyAction, HotkeySpec>,
    ) -> Result<HotkeySyncReport, SysError> {
        let errors = bindings
            .iter()
            .map(|(&action, &spec)| HotkeyRegistrationError {
                action,
                spec,
                kind: HotkeyRegistrationFailureKind::UnsupportedPlatform,
                message: UNSUPPORTED_MESSAGE.to_owned(),
            })
            .collect();
        Ok(HotkeySyncReport {
            registered: BTreeMap::new(),
            errors,
        })
    }

    /// Reports [`HotkeyRegistrationFailureKind::UnsupportedPlatform`].
    pub fn register(
        &self,
        action: HotkeyAction,
        spec: HotkeySpec,
    ) -> Result<(), HotkeyRegistrationError> {
        Err(HotkeyRegistrationError {
            action,
            spec,
            kind: HotkeyRegistrationFailureKind::UnsupportedPlatform,
            message: UNSUPPORTED_MESSAGE.to_owned(),
        })
    }

    /// No-op on macOS.
    pub fn unregister(&self, _action: HotkeyAction) -> Result<(), SysError> {
        Ok(())
    }

    /// No-op on macOS.
    pub fn unregister_all(&self) -> Result<(), SysError> {
        Ok(())
    }

    /// Always returns an empty binding map on macOS.
    pub fn active_bindings(&self) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, SysError> {
        Ok(BTreeMap::new())
    }

    /// No-op on macOS.
    pub fn shutdown(&self) {}
}
