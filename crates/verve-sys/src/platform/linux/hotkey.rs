//! Linux global hotkey manager stub (reserved for XDG GlobalShortcuts portal integration).

use std::collections::BTreeMap;

use crate::hotkey::{
    HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
    HotkeySyncReport,
};
use crate::{OsEventBus, SysError};

const UNSUPPORTED_MESSAGE: &str = "global hotkeys are currently only supported on Windows";

/// No-op global hotkey manager stub for Linux/Unix.
#[derive(Debug, Default)]
pub struct GlobalHotkeyManager;

impl GlobalHotkeyManager {
    /// Returns `false` on Linux until XDG GlobalShortcuts portal bindings are added.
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

    /// No-op on Linux.
    pub fn unregister(&self, _action: HotkeyAction) -> Result<(), SysError> {
        Ok(())
    }

    /// No-op on Linux.
    pub fn unregister_all(&self) -> Result<(), SysError> {
        Ok(())
    }

    /// Always returns an empty binding map on Linux.
    pub fn active_bindings(&self) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, SysError> {
        Ok(BTreeMap::new())
    }

    /// No-op on Linux.
    pub fn shutdown(&self) {}
}
