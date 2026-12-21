//! Routing rules, connections, logs, and egress IP commands.

use std::path::PathBuf;

use tokio::sync::oneshot;
use verve_kernel::{LogLevel, RuleSnapshot};

use crate::commands::{AppCommand, CommandBus};
use crate::error::CoreError;
use crate::exit_ip::ExitIpInfo;

/// Activity inspection and log/connection management commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum ActivityCommand {
    /// Fetches active routing rules and external rule providers into `ActivitySlice`.
    RefreshRules {
        /// Optional reply channel receiving [`RuleSnapshot`].
        reply: Option<oneshot::Sender<Result<RuleSnapshot, CoreError>>>,
    },
    /// Closes a specific active connection (`Some(id)`) or all active connections (`None`).
    CloseConnection {
        /// Target connection identifier, or `None` to close all connections.
        id: Option<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Clears the in-memory `ActivitySlice::logs` ring buffer and bumps its revision.
    ClearLogs {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Clears the bounded `ActivitySlice::closed_connections` history ring buffer.
    ClearClosedConnections {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Resets the session-scoped per-process and per-domain connection traffic aggregator.
    ResetConnectionStats {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Atomically exports sanitized entries from the in-memory `ActivitySlice::logs` buffer
    /// as plain text to `output_path`, optionally filtered by minimum severity level and query.
    ExportLogsText {
        /// Destination `.txt` file path.
        output_path: PathBuf,
        /// Optional minimum severity threshold (`>= min_level`).
        min_level: Option<LogLevel>,
        /// Optional case-insensitive substring query against log payloads.
        query: Option<String>,
        /// Optional reply channel receiving the number of exported log lines.
        reply: Option<oneshot::Sender<Result<usize, CoreError>>>,
    },
    /// Performs an on-demand egress IP lookup (via local proxy when running in non-Direct mode, else direct).
    LookupExitIp {
        /// Optional reply channel receiving [`ExitIpInfo`].
        reply: Option<oneshot::Sender<Result<ExitIpInfo, CoreError>>>,
    },
}

impl CommandBus {
    /// Fetches active routing rules and rule providers into `ActivitySlice`.
    pub async fn refresh_rules(&self) -> Result<RuleSnapshot, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::RefreshRules { reply: Some(reply) })
        })
        .await
    }

    /// Closes a specific active connection (`Some(id)`) or all active connections (`None`).
    pub async fn close_connection(&self, id: Option<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::CloseConnection {
                id,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Clears the in-memory log buffer in `ActivitySlice`.
    pub async fn clear_logs(&self) -> Result<(), CoreError> {
        self.call(|reply| AppCommand::Activity(ActivityCommand::ClearLogs { reply: Some(reply) }))
            .await
    }

    /// Clears the bounded `ActivitySlice::closed_connections` history ring buffer.
    pub async fn clear_closed_connections(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::ClearClosedConnections { reply: Some(reply) })
        })
        .await
    }

    /// Resets session-scoped per-process and per-domain connection traffic statistics.
    pub async fn reset_connection_stats(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::ResetConnectionStats { reply: Some(reply) })
        })
        .await
    }

    /// Atomically exports in-memory kernel logs as plain text (`[HH:MM:SS.mmm] [LEVEL] payload`).
    pub async fn export_logs_text(
        &self,
        output_path: impl Into<PathBuf>,
    ) -> Result<usize, CoreError> {
        self.export_logs_text_filtered(output_path, None, None)
            .await
    }

    /// Atomically exports sanitized in-memory kernel logs matching optional `min_level` (`>=`)
    /// and case-insensitive substring `query` as plain text (`[HH:MM:SS.mmm] [LEVEL] payload`).
    pub async fn export_logs_text_filtered(
        &self,
        output_path: impl Into<PathBuf>,
        min_level: Option<LogLevel>,
        query: Option<String>,
    ) -> Result<usize, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::ExportLogsText {
                output_path: output_path.into(),
                min_level,
                query,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Performs an on-demand egress IP lookup (via local proxy if kernel is running and mode != Direct).
    pub async fn lookup_exit_ip(&self) -> Result<ExitIpInfo, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::LookupExitIp { reply: Some(reply) })
        })
        .await
    }
}
