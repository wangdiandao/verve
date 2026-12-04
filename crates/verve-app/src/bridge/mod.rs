//! In-process zero-serialization bridge between `verve-core` (Tokio) and GPUI views.

pub mod commands;
pub mod proxy_groups;
pub mod store;
pub mod telemetry_lease;

pub use commands::{
    CommandDispatcher, NOTIFICATION_BACKLOG_CAPACITY, TOAST_REPLAY_LIMIT, ToastNotification,
    coalesce_toast_backlog,
};
pub use store::{DomainChanged, UiStore};
pub use telemetry_lease::{TelemetrySource, UiTelemetryLease};
