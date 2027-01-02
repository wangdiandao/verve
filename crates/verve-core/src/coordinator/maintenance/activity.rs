//! Rules, connections, usage commands and activity exports.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use verve_kernel::{LogLevel, ProxyKernel, RuleSnapshot};
use verve_sys::trim_process_working_set;

use crate::commands::ActivityCommand;
use crate::coordinator::{AppCoordinator, InternalEvent, send_reply};
use crate::diagnostics::{collect_known_secrets_for_export, write_logs_text_file_filtered};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(in crate::coordinator) async fn dispatch_activity_command(
        &mut self,
        command: ActivityCommand,
    ) {
        match command {
            ActivityCommand::SetUsageRecording { enabled, reply } => {
                let result = self.set_usage_recording(enabled).await;
                send_reply("set_usage_recording", reply, result);
            }
            ActivityCommand::SetUsageScope { scope, reply } => {
                let result = self.set_usage_scope(scope).await;
                send_reply("set_usage_scope", reply, result);
            }
            ActivityCommand::UsageDetails {
                period,
                range,
                dimension,
                reply,
            } => {
                let result = self.usage_details(period, range, dimension).await;
                send_reply("usage_details", reply, result);
            }
            ActivityCommand::UsageHistory {
                period,
                range,
                reply,
            } => {
                let result = self.usage_history(period, range).await;
                send_reply("usage_history", reply, result);
            }
            ActivityCommand::ClearUsageHistory { reply } => {
                let result = self.clear_usage_history().await;
                send_reply("clear_usage_history", reply, result);
            }
            ActivityCommand::RefreshRules { reply } => {
                let res = self.handle_refresh_rules().await;
                send_reply("refresh_rules", reply, res);
            }
            ActivityCommand::CloseConnection { id, reply } => {
                let res = self.handle_close_connection(id).await;
                send_reply("close_connection", reply, res);
            }
            ActivityCommand::DisconnectSelection { selection, reply } => {
                let kernel = self.kernel.clone();
                let snapshots = self.snapshots.clone();
                let tx = self.internal_tx.clone();
                tokio::spawn(async move {
                    let (successful, report) =
                        crate::coordinator::disconnect::run(&*kernel, &snapshots, selection).await;
                    let _ = tx.send(InternalEvent::Disconnected {
                        successful,
                        report,
                        reply,
                    });
                });
            }
            ActivityCommand::ClearLogs { reply } => {
                self.handle_clear_logs();
                send_reply("clear_logs", reply, Ok(()));
            }
            ActivityCommand::ClearClosedConnections { reply } => {
                self.handle_clear_closed_connections();
                send_reply("clear_closed_connections", reply, Ok(()));
            }
            ActivityCommand::ResetConnectionStats { reply } => {
                self.telemetry.reset_connection_stats();
                send_reply("reset_connection_stats", reply, Ok(()));
            }
            ActivityCommand::ExportLogsText {
                output_path,
                min_level,
                query,
                reply,
            } => {
                let res = self
                    .handle_export_logs_text(output_path, min_level, query)
                    .await;
                send_reply("export_logs_text", reply, res);
            }
            ActivityCommand::LookupExitIp { reply } => {
                self.handle_lookup_exit_ip(reply);
            }
        }
    }

    async fn refresh_rule_files(&mut self) {
        let Some(previous) = self.snapshots.snapshot().profiles.compiled_rules.clone() else {
            return;
        };
        let runtime = self.config_manager.runtime_dir();
        if self.rule_files.is_empty() {
            return;
        }
        let files = self.rule_files.clone();
        let active = previous.clone();
        if let Ok(Some(updated)) = tokio::task::spawn_blocking(move || {
            let mut next = (*active).clone();
            crate::coordinator::rule_files::update(&runtime, &files, &mut next);
            (next != *active).then_some(next)
        })
        .await
        {
            self.snapshots
                .publish_profiles(|p| p.compiled_rules = Some(Arc::new(updated)));
        }
    }

    pub(in crate::coordinator) async fn handle_refresh_rules(
        &mut self,
    ) -> Result<RuleSnapshot, CoreError> {
        self.refresh_rule_files().await;
        let snapshot = self.kernel.fetch_rules().await?;
        self.snapshots.publish_activity(|activity| {
            activity.rules = Arc::new(snapshot.rules.clone());
            activity.rule_providers = Arc::new(snapshot.providers.clone());
        });
        Ok(snapshot)
    }

    async fn handle_close_connection(&mut self, id: Option<String>) -> Result<(), CoreError> {
        self.kernel.close_connection(id.as_deref()).await?;
        self.snapshots.publish_activity(|activity| match &id {
            Some(target_id) => {
                let filtered: Vec<_> = activity
                    .connections
                    .iter()
                    .filter(|conn| conn.id != *target_id)
                    .cloned()
                    .collect();
                activity.connections = Arc::new(filtered);
            }
            None => {
                activity.connections = Arc::new(Vec::new());
            }
        });
        Ok(())
    }

    fn handle_clear_logs(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.logs = Arc::new(VecDeque::new());
        });
    }

    fn handle_clear_closed_connections(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.closed_connections = Arc::new(VecDeque::new());
        });
    }

    async fn handle_export_logs_text(
        &mut self,
        output_path: PathBuf,
        min_level: Option<LogLevel>,
        query: Option<String>,
    ) -> Result<usize, CoreError> {
        let logs = Arc::clone(&self.snapshots.snapshot().activity.logs);
        let syncable = self.syncable.clone();
        let local = self.local.clone();
        let runtime_dir = self.config_manager.runtime_dir();
        tokio::task::spawn_blocking(move || {
            let secrets = collect_known_secrets_for_export(&syncable, &local, &runtime_dir);
            write_logs_text_file_filtered(
                &logs,
                min_level,
                query.as_deref(),
                &output_path,
                &secrets,
            )
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
    }

    pub(super) fn handle_trim_idle_memory(&self) -> bool {
        let snap = self.snapshots.snapshot();
        if !snap.activity.connections.is_empty() || !snap.activity.rules.is_empty() {
            self.snapshots.publish_activity(|activity| {
                if !activity.connections.is_empty() {
                    activity.connections = Arc::new(Vec::new());
                }
                if !activity.rules.is_empty() {
                    activity.rules = Arc::new(Vec::new());
                }
            });
        }
        trim_process_working_set()
    }
}
