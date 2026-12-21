//! In-process zero-serialization bridge between `verve-core` (Tokio) and GPUI views.

pub mod commands;
pub mod proxy_groups;
pub mod store;
pub mod telemetry_lease;
pub mod terminal_proxy;

pub use commands::{
    CommandDispatcher, NOTIFICATION_BACKLOG_CAPACITY, TOAST_REPLAY_LIMIT, ToastAction,
    ToastNotification, apply_remote_import_feedback, coalesce_toast_backlog, redact_toast_host,
};
pub use store::{DomainChanged, UiStore};
pub use telemetry_lease::{TelemetrySource, UiTelemetryLease};
pub use terminal_proxy::{
    DEFAULT_NO_PROXY, LOOPBACK_PROXY_HOST, TerminalShell, detect_primary_lan_ipv4,
    format_terminal_proxy_command, resolve_terminal_proxy_host, select_primary_lan_ipv4,
};
