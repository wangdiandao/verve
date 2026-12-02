//! Normalized host OS events and broadcast event bus.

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

/// Broadcast bus for delivering [`OsEvent`] and deep-link URL notifications to subscribers.
#[derive(Debug, Clone)]
pub struct OsEventBus {
    tx: broadcast::Sender<OsEvent>,
    deep_link_tx: broadcast::Sender<String>,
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
        Self { tx, deep_link_tx }
    }

    /// Emits `event` to all active subscribers and returns the number of notified receivers.
    pub fn emit(&self, event: OsEvent) -> usize {
        self.tx.send(event).unwrap_or(0)
    }

    /// Subscribes to future [`OsEvent`] notifications emitted on this bus.
    pub fn subscribe(&self) -> broadcast::Receiver<OsEvent> {
        self.tx.subscribe()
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
