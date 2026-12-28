//! Routing rules, connections, logs, and egress IP commands.

use std::path::PathBuf;

use tokio::sync::oneshot;
use verve_kernel::{LogLevel, RuleSnapshot};

use crate::commands::{AppCommand, CommandBus};
use crate::error::CoreError;
use crate::exit_ip::ExitIpInfo;

/// Captured identities from one active connection frame, including a paused frame.
#[derive(Debug)]
pub struct ConnectionSelection {
    /// Lifetime of the kernel supplying this frame.
    pub generation: u64,
    /// Unique pairs of connection ID and start time in Unix milliseconds.
    pub targets: std::collections::HashSet<(String, u64)>,
}

/// Outcome for every confirmed identity.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DisconnectReport {
    /// Successful kernel requests.
    pub disconnected: usize,
    /// Identities absent from the latest active frame.
    pub gone: usize,
    /// Rejected requests or invalid IDs.
    pub failed: usize,
    /// Requests withheld after the kernel changed.
    pub skipped: usize,
}

/// Activity inspection and log/connection management commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum ActivityCommand {
    /// Enable or pause device-local byte accounting.
    SetUsageRecording {
        /// Desired recording state.
        enabled: bool,
        /// Completion after the local preference is committed.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Change the detail categories collected while recording.
    SetUsageScope {
        /// Independently authorized categories.
        scope: crate::UsageScope,
        /// Completion after applying the selection.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Read a single dimension without mixing it into totals.
    UsageDetails {
        /// Hour or day.
        period: verve_config::UsagePeriod,
        /// Half-open UTC range.
        range: std::ops::Range<i64>,
        /// One authorized or previously recorded category.
        dimension: verve_config::UsageDimension,
        /// Retained observations.
        reply: Option<oneshot::Sender<Result<Vec<verve_config::UsageDetailBucket>, CoreError>>>,
    },
    /// Read local UTC buckets, including the current partial sample.
    UsageHistory {
        /// Width of the requested buckets.
        period: verve_config::UsagePeriod,
        /// Half-open range of bucket start times.
        range: std::ops::Range<i64>,
        /// Result for this query.
        reply: Option<oneshot::Sender<Result<crate::UsageHistory, CoreError>>>,
    },
    /// Erase local totals and begin a new sampling interval.
    ClearUsageHistory {
        /// Completion after the writer has reset.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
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
    /// Disconnects only identities frozen at confirmation.
    DisconnectSelection {
        /// Confirmed connection identities.
        selection: ConnectionSelection,
        /// Receives the summary after the activity snapshot is reconciled.
        reply: oneshot::Sender<Result<DisconnectReport, CoreError>>,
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
    /// Enable or pause recording on this device.
    pub async fn set_usage_recording(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::SetUsageRecording {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }
    /// Change collection permissions on the active recorder.
    pub async fn set_usage_scope(&self, scope: crate::UsageScope) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::SetUsageScope {
                scope,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Query one category of retained usage, even while recording is paused.
    pub async fn usage_details(
        &self,
        period: verve_config::UsagePeriod,
        range: std::ops::Range<i64>,
        dimension: verve_config::UsageDimension,
    ) -> Result<Vec<verve_config::UsageDetailBucket>, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::UsageDetails {
                period,
                range,
                dimension,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Read all UTC bucket starts inside the half-open Unix time range.
    pub async fn usage_history(
        &self,
        period: verve_config::UsagePeriod,
        range: std::ops::Range<i64>,
    ) -> Result<crate::UsageHistory, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::UsageHistory {
                period,
                range,
                reply: Some(reply),
            })
        })
        .await
    }
    /// Clear only this device's persisted usage and reset the sampler.
    pub async fn clear_usage_history(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::ClearUsageHistory { reply: Some(reply) })
        })
        .await
    }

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

    /// Disconnects the confirmed set without affecting later arrivals.
    pub async fn disconnect_selection(
        &self,
        selection: ConnectionSelection,
    ) -> Result<DisconnectReport, CoreError> {
        self.call(|reply| {
            AppCommand::Activity(ActivityCommand::DisconnectSelection { selection, reply })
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
