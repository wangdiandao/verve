//! macOS power/network monitor stub (reserved for NSWorkspace / SCDynamicStore integration).

use crate::{OsEventBus, SysError};

pub(crate) struct PlatformPowerNetMonitor;

impl PlatformPowerNetMonitor {
    pub(crate) fn start(_bus: OsEventBus) -> Result<Self, SysError> {
        Ok(Self)
    }

    pub(crate) fn is_active(&self) -> bool {
        false
    }

    pub(crate) fn shutdown(&mut self) {}
}
