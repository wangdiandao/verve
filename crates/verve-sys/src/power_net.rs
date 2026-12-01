//! Host sleep/wake and network-interface change event monitor feeding [`OsEventBus`].

use crate::{OsEventBus, SysError};

/// RAII handle to the platform power-resume (`OsEvent::WakeUp`) and network-change
/// (`OsEvent::NetworkChanged`) background listener.
///
/// Stopping and releasing OS subscriptions happens automatically on [`Drop`].
pub struct PowerNetMonitor {
    inner: crate::platform::power_net::PlatformPowerNetMonitor,
}

impl std::fmt::Debug for PowerNetMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PowerNetMonitor")
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

impl PowerNetMonitor {
    /// Starts the platform power/network listener forwarding normalized events onto `bus`.
    pub fn start(bus: OsEventBus) -> Result<Self, SysError> {
        let inner = crate::platform::power_net::PlatformPowerNetMonitor::start(bus)?;
        Ok(Self { inner })
    }

    /// Returns `true` when the OS listener is actively subscribed to host power/network events.
    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// Gracefully stops the listener and releases all OS notification registrations.
    pub fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}

impl Drop for PowerNetMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_net_monitor_starts_and_shuts_down_cleanly() {
        let bus = OsEventBus::default();
        let mut monitor = PowerNetMonitor::start(bus).expect("monitor should start cleanly");
        #[cfg(windows)]
        assert!(monitor.is_active());
        monitor.shutdown();
        assert!(!monitor.is_active());
        // Idempotent second shutdown.
        monitor.shutdown();
    }
}
