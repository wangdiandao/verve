//! Normalized host OS events and broadcast event bus.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::hotkey::HotkeyAction;

/// Default channel capacity for [`OsEventBus`].
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 64;

/// Normalized host power, network topology, session-end, single-instance, and global hotkey events emitted by platform listeners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OsEvent {
    /// The host resumed from sleep or hibernation.
    WakeUp,
    /// Active network interfaces or routing tables changed.
    NetworkChanged,
    /// The host OS user session is ending (logoff, shutdown, or restart).
    SessionEnding,
    /// A secondary application launch requested activating the primary instance window.
    ActivatePrimaryInstance,
    /// A registered global hotkey was triggered by the user.
    HotkeyTriggered(HotkeyAction),
}

/// Broadcast bus for delivering [`OsEvent`], suspend notifications, and deep-link URL notifications
/// to subscribers, plus an optional completion acknowledgement signal for OS session shutdown.
#[derive(Debug, Clone)]
pub struct OsEventBus {
    tx: broadcast::Sender<OsEvent>,
    deep_link_tx: broadcast::Sender<String>,
    suspend_tx: broadcast::Sender<()>,
    suspended: Arc<AtomicBool>,
    session_end_ack: Arc<(Mutex<bool>, Condvar)>,
}

impl Default for OsEventBus {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_BUS_CAPACITY)
    }
}

impl OsEventBus {
    /// Creates a new event bus with the given ring buffer `capacity`.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        let (tx, _rx) = broadcast::channel(cap);
        let (deep_link_tx, _deep_rx) = broadcast::channel(cap);
        let (suspend_tx, _suspend_rx) = broadcast::channel(cap);
        Self {
            tx,
            deep_link_tx,
            suspend_tx,
            suspended: Arc::default(),
            session_end_ack: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    /// Emits `event` to all active subscribers and returns the number of notified receivers.
    pub fn emit(&self, event: OsEvent) -> usize {
        if event == OsEvent::WakeUp {
            self.suspended.store(false, Ordering::Release);
        }
        self.tx.send(event).unwrap_or(0)
    }

    /// Subscribes to future [`OsEvent`] notifications emitted on this bus.
    pub fn subscribe(&self) -> broadcast::Receiver<OsEvent> {
        self.tx.subscribe()
    }

    /// Emits a host power-suspend notification (e.g. Windows `PBT_APMSUSPEND` / S0ix entry)
    /// without breaking exhaustive matches on [`OsEvent`].
    pub fn emit_suspend(&self) -> usize {
        self.suspended.store(true, Ordering::Release);
        self.suspend_tx.send(()).unwrap_or(0)
    }

    /// Latest host power state, independent of the order in which the two queues drain.
    pub fn is_suspended(&self) -> bool {
        self.suspended.load(Ordering::Acquire)
    }

    /// Subscribes to host power-suspend notifications emitted on this bus.
    pub fn subscribe_suspend(&self) -> broadcast::Receiver<()> {
        self.suspend_tx.subscribe()
    }

    /// Signals to the OS session-end handler (for example Windows `WM_ENDSESSION`) that urgent
    /// shutdown cleanup (such as restoring WinINET system proxy settings) has completed so the
    /// OS shutdown wait can finish immediately.
    pub fn notify_session_end_complete(&self) {
        let (lock, cv) = &*self.session_end_ack;
        let mut completed = lock.lock().unwrap_or_else(|p| p.into_inner());
        *completed = true;
        cv.notify_all();
    }

    /// Resets the session-end completion acknowledgement flag before emitting
    /// [`OsEvent::SessionEnding`].
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn reset_session_end_ack(&self) {
        let (lock, _) = &*self.session_end_ack;
        let mut completed = lock.lock().unwrap_or_else(|p| p.into_inner());
        *completed = false;
    }

    /// Waits up to `timeout` for [`Self::notify_session_end_complete`] to be invoked.
    ///
    /// Returns `true` if acknowledged before `timeout`, or `false` if the wait timed out.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn wait_for_session_end_ack(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.session_end_ack;
        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let (completed, _) = cv
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap_or_else(|p| p.into_inner());
        *completed
    }

    /// Emits a forwarded deep-link URL (for example `clash://install-config?...`) to subscribers.
    pub fn emit_deep_link(&self, url: impl Into<String>) -> usize {
        self.deep_link_tx.send(url.into()).unwrap_or(0)
    }

    /// Subscribes to forwarded deep-link URL notifications emitted on this bus.
    pub fn subscribe_deep_links(&self) -> broadcast::Receiver<String> {
        self.deep_link_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn event_bus_delivers_events_and_deep_links_to_multiple_subscribers() {
        let bus = OsEventBus::default();
        let mut rx1 = bus.subscribe();
        let mut rx2 = bus.subscribe();
        let mut dl_rx = bus.subscribe_deep_links();

        assert_eq!(bus.emit(OsEvent::WakeUp), 2);
        assert_eq!(bus.emit(OsEvent::NetworkChanged), 2);
        assert_eq!(bus.emit(OsEvent::SessionEnding), 2);
        assert_eq!(bus.emit(OsEvent::ActivatePrimaryInstance), 2);
        assert_eq!(
            bus.emit(OsEvent::HotkeyTriggered(HotkeyAction::ToggleWindow)),
            2
        );
        assert_eq!(
            bus.emit_deep_link("clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub"),
            1
        );

        for expected in [
            OsEvent::WakeUp,
            OsEvent::NetworkChanged,
            OsEvent::SessionEnding,
            OsEvent::ActivatePrimaryInstance,
            OsEvent::HotkeyTriggered(HotkeyAction::ToggleWindow),
        ] {
            assert_eq!(rx1.recv().await.unwrap(), expected);
            assert_eq!(rx2.recv().await.unwrap(), expected);
        }
        assert_eq!(
            dl_rx.recv().await.unwrap(),
            "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub"
        );
    }
}
