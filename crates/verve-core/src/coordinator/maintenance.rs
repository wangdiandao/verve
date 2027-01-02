//! Activity, settings, backups, WebDAV sync, log retention, updates, diagnostics, and memory trim.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use verve_config::{
    ConfigError, KV_META_WEBDAV_FINGERPRINT, KV_META_WEBDAV_LAST_SYNC, StateStore, SyncableConfig,
    WebDavConfig,
};
use verve_kernel::{KernelSupervisor, LogLevel, ProxyKernel, ProxyMode, RuleSnapshot};
use verve_sync::{
    BackupMeta, DynBackupBackend, KEEP_AUTO_SNAPSHOTS, LocalSafetySnapshot, WebDavBackend,
    WebDavDirectBypass, WebDavEndpoint, create_encrypted_archive_with_fingerprint,
    export_encrypted_archive_to_file, list_local_safety_snapshots, restore_local_safety_snapshot,
    select_auto_snapshots_to_prune, syncable_fingerprint,
};
use verve_sys::{is_process_elevated, trim_process_working_set};

use crate::commands::{ActivityCommand, AppDirectories, MaintenanceCommand, SettingsCommand};
use crate::coordinator::builder::default_auto_launch_backend;
use crate::coordinator::lifecycle::flush_dns_cache_best_effort;
use crate::coordinator::network::probe_service_status_detailed;
use crate::coordinator::{
    AppCoordinator, InternalEvent, now_unix_secs, parse_proxy_mode, send_reply,
};
use crate::diagnostics::{
    DiagnosticBuildInput, DiagnosticPreview, build_diagnostic_preview,
    collect_known_secrets_for_export, install_mode_label, read_sanitized_latest_crash_log,
    write_diagnostic_bundle_zip, write_logs_text_file_filtered,
};
use crate::direct_bypass::{DirectDnsLookup, discover_direct_bypass_async, make_kernel_dns_lookup};
use crate::error::CoreError;
use crate::exit_ip::{ExitIpInfo, ExitIpRoute};
use crate::snapshot::{ServiceStatus, WebDavSyncOutcome, WebDavSyncStatus};
use crate::subscription::ProxyCredentials;
use crate::updater::{UpdateCheckResult, UpdateProgress, UpdateStage};

/// Interval between automatic release checks while Verve stays resident (12 hours).
const AUTO_UPDATE_CHECK_INTERVAL_SECS: i64 = 12 * 60 * 60;

/// Base exponential backoff delay after a failed scheduled WebDAV auto-sync (5 minutes).
pub(super) const WEBDAV_FAILURE_BACKOFF_BASE_SECS: i64 = 5 * 60;

/// Maximum UTF-8 byte length stored in `webdav:last_sync` for a redacted error detail.
const MAX_WEBDAV_SYNC_ERROR_BYTES: usize = 512;

/// Serialized schedule/status payload persisted in `state.db` under `kv_meta` key
/// [`KV_META_WEBDAV_LAST_SYNC`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedWebDavSyncMeta {
    #[serde(default)]
    last_success_unix_secs: Option<i64>,
    #[serde(default)]
    last_attempt_unix_secs: Option<i64>,
    #[serde(default)]
    last_checked_unix_secs: Option<i64>,
    #[serde(default)]
    consecutive_failures: u32,
    #[serde(default)]
    last_error_redacted: Option<String>,
    #[serde(default)]
    last_outcome: Option<WebDavSyncOutcome>,
}

/// In-memory mirror of `state.db` `kv_meta` WebDAV scheduling keys (`webdav:last_sync` and
/// `webdav:fingerprint`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WebDavSyncScheduleState {
    meta: PersistedWebDavSyncMeta,
    last_fingerprint: Option<String>,
}

/// Outcome produced by the background WebDAV backup task.
pub(crate) enum WebDavBackupOutcome {
    Uploaded {
        meta: BackupMeta,
        fingerprint: String,
    },
    SkippedUnchanged {
        fingerprint: String,
    },
}

/// Computes bounded exponential backoff in seconds: `min(interval_secs, base_secs * 2^(n-1))`.
pub(super) fn webdav_failure_backoff_secs(
    interval_secs: i64,
    consecutive_failures: u32,
    base_secs: i64,
) -> i64 {
    let clamped_interval = interval_secs.max(1);
    let clamped_base = base_secs.max(1);
    let shift = consecutive_failures.saturating_sub(1).min(10);
    let exp = clamped_base.saturating_mul(1_i64 << shift);
    exp.min(clamped_interval).max(1)
}

impl WebDavSyncScheduleState {
    fn is_due(&self, now_unix: i64, interval_secs: i64, backoff_base_secs: i64) -> bool {
        if self.meta.consecutive_failures > 0 {
            let delay = webdav_failure_backoff_secs(
                interval_secs,
                self.meta.consecutive_failures,
                backoff_base_secs,
            );
            let reference = self
                .meta
                .last_attempt_unix_secs
                .or(self.meta.last_checked_unix_secs)
                .or(self.meta.last_success_unix_secs);
            reference.is_none_or(|ts| now_unix.saturating_sub(ts) >= delay)
        } else {
            let reference = self
                .meta
                .last_checked_unix_secs
                .or(self.meta.last_success_unix_secs);
            reference.is_none_or(|ts| now_unix.saturating_sub(ts) >= interval_secs)
        }
    }

    pub(super) fn to_runtime_status(
        &self,
        webdav: &WebDavConfig,
        backoff_base_secs: i64,
    ) -> Option<WebDavSyncStatus> {
        let outcome = self.meta.last_outcome?;
        let at_unix_secs = match outcome {
            WebDavSyncOutcome::Uploaded => self
                .meta
                .last_success_unix_secs
                .or(self.meta.last_checked_unix_secs)
                .or(self.meta.last_attempt_unix_secs)?,
            WebDavSyncOutcome::SkippedUnchanged => self
                .meta
                .last_checked_unix_secs
                .or(self.meta.last_success_unix_secs)?,
            WebDavSyncOutcome::Failed => self
                .meta
                .last_attempt_unix_secs
                .or(self.meta.last_checked_unix_secs)?,
        };

        let next_retry_at_unix_secs = if outcome == WebDavSyncOutcome::Failed
            && webdav.enabled
            && self.meta.consecutive_failures > 0
            && let Some(mins) = webdav.auto_sync_interval_mins
            && mins > 0
        {
            let interval_secs = i64::from(mins).saturating_mul(60);
            let delay = webdav_failure_backoff_secs(
                interval_secs,
                self.meta.consecutive_failures,
                backoff_base_secs,
            );
            Some(at_unix_secs.saturating_add(delay))
        } else {
            None
        };

        Some(WebDavSyncStatus {
            outcome,
            at_unix_secs,
            last_success_unix_secs: self.meta.last_success_unix_secs,
            consecutive_failures: self.meta.consecutive_failures,
            next_retry_at_unix_secs,
            error_redacted: if outcome == WebDavSyncOutcome::Failed {
                self.meta.last_error_redacted.clone()
            } else {
                None
            },
        })
    }
}

pub(super) fn load_webdav_sync_state(store: &StateStore) -> WebDavSyncScheduleState {
    let meta = match store.get_kv_meta(KV_META_WEBDAV_LAST_SYNC) {
        Ok(Some((raw, updated_at))) => {
            if let Ok(parsed) = serde_json::from_str::<PersistedWebDavSyncMeta>(&raw) {
                parsed
            } else if let Ok(ts) = raw.trim().parse::<i64>() {
                PersistedWebDavSyncMeta {
                    last_success_unix_secs: Some(ts),
                    last_checked_unix_secs: Some(updated_at.max(ts)),
                    last_outcome: Some(WebDavSyncOutcome::Uploaded),
                    ..Default::default()
                }
            } else {
                tracing::warn!("ignoring malformed kv_meta `{KV_META_WEBDAV_LAST_SYNC}` entry");
                PersistedWebDavSyncMeta::default()
            }
        }
        Ok(None) => PersistedWebDavSyncMeta::default(),
        Err(err) => {
            tracing::warn!(error = %err, "failed to load kv_meta `{KV_META_WEBDAV_LAST_SYNC}`");
            PersistedWebDavSyncMeta::default()
        }
    };
    let last_fingerprint = match store.get_kv_meta(KV_META_WEBDAV_FINGERPRINT) {
        Ok(Some((fp, _))) => {
            let trimmed = fp.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load kv_meta `{KV_META_WEBDAV_FINGERPRINT}`");
            None
        }
    };
    WebDavSyncScheduleState {
        meta,
        last_fingerprint,
    }
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &input[..end])
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_activity_command(&mut self, command: ActivityCommand) {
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
                        super::disconnect::run(&*kernel, &snapshots, selection).await;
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

    pub(super) async fn dispatch_settings_command(&mut self, command: SettingsCommand) {
        match command {
            SettingsCommand::SetThemeMode { mode, reply } => {
                let res = self.handle_set_theme_mode(mode);
                send_reply("set_theme_mode", reply, res);
            }
            SettingsCommand::SetThemeSeedColor { seed_argb, reply } => {
                let res = self.handle_set_theme_seed_color(seed_argb);
                send_reply("set_theme_seed_color", reply, res);
            }
            SettingsCommand::SetHighContrast { enabled, reply } => {
                let mut local = self.local.clone();
                local.high_contrast = enabled;
                send_reply(
                    "set_high_contrast",
                    reply,
                    self.save_appearance(local, None),
                );
            }
            SettingsCommand::ResetAppearance { reply } => {
                let mut local = self.local.clone();
                local.high_contrast = false;
                local.ui_density = verve_config::LocalMachineConfig::default().ui_density;
                let mut sync = self.syncable.clone();
                sync.theme_mode = SyncableConfig::default().theme_mode;
                sync.theme_seed_color = None;
                let changed = sync.theme_mode != self.syncable.theme_mode
                    || self.syncable.theme_seed_color.is_some();
                send_reply(
                    "reset_appearance",
                    reply,
                    self.save_appearance(local, changed.then_some(sync)),
                );
            }
            SettingsCommand::SetUiDensity { density, reply } => {
                let res = self.handle_set_ui_density(density);
                send_reply("set_ui_density", reply, res);
            }
            SettingsCommand::SetTerminalShell { shell, reply } => {
                let res = self.handle_set_terminal_shell(shell);
                send_reply("set_terminal_shell", reply, res);
            }
            SettingsCommand::SetLocale { locale, reply } => {
                let res = self.handle_set_locale(locale);
                send_reply("set_locale", reply, res);
            }
            SettingsCommand::SetAutoLaunch { enabled, reply } => {
                let res = self.handle_set_auto_launch(enabled);
                send_reply("set_auto_launch", reply, res);
            }
            SettingsCommand::SetServiceMode { enabled, reply } => {
                let res = self.handle_set_service_mode(enabled).await;
                send_reply("set_service_mode", reply, res);
            }
            SettingsCommand::ServiceAction { action, reply } => {
                self.dispatch_service_action(action, reply).await;
            }
            SettingsCommand::SetSilentStart { enabled, reply } => {
                let res = self.handle_set_silent_start(enabled);
                send_reply("set_silent_start", reply, res);
            }
            SettingsCommand::SetLogRetentionDays { days, reply } => {
                let res = self.handle_set_log_retention_days(days).await;
                send_reply("set_log_retention_days", reply, res);
            }
            SettingsCommand::UpdateHotkeys { hotkeys, reply } => {
                let res = self.handle_update_hotkeys(hotkeys);
                send_reply("update_hotkeys", reply, res);
            }
            SettingsCommand::SetConfirmOnExit { enabled, reply } => {
                let res = self.handle_set_confirm_on_exit(enabled);
                send_reply("set_confirm_on_exit", reply, res);
            }
            SettingsCommand::SetAutoCheckUpdates { enabled, reply } => {
                let res = self.handle_set_auto_check_updates(enabled);
                send_reply("set_auto_check_updates", reply, res);
            }
            SettingsCommand::SetSkippedUpdateVersion { version, reply } => {
                let res = self.handle_set_skipped_update_version(version);
                send_reply("set_skipped_update_version", reply, res);
            }
            SettingsCommand::SetWindowGeometry {
                width,
                height,
                reply,
            } => {
                let res = self.handle_set_window_geometry(width, height);
                send_reply("set_window_geometry", reply, res);
            }
            SettingsCommand::ResetDefaultSettings {
                preserve_profiles,
                reply,
            } => {
                let res = self.handle_reset_default_settings(preserve_profiles).await;
                send_reply("reset_default_settings", reply, res);
            }
        }
    }

    pub(super) async fn dispatch_maintenance_command(
        &mut self,
        command: MaintenanceCommand,
    ) -> bool {
        match command {
            MaintenanceCommand::LocalBackup { action, reply } => {
                self.local_backup_command(action, reply)
            }
            MaintenanceCommand::CleanupLogsNow { reply } => {
                let res = self.handle_cleanup_logs_now().await;
                send_reply("cleanup_logs_now", reply, res);
            }
            MaintenanceCommand::ExportLocalBackup {
                dest_path,
                passphrase,
                reply,
            } => {
                let res = self.handle_export_local_backup(dest_path, passphrase).await;
                send_reply("export_local_backup", reply, res);
            }
            MaintenanceCommand::PreviewBackupRestore {
                source,
                passphrase,
                reply,
            } => self.spawn_backup_preview(source, passphrase, reply),
            MaintenanceCommand::ApplyBackupRestore { preview, reply } => {
                let result = self.apply_backup_preview(*preview).await;
                send_reply("apply_backup_restore", Some(reply), result);
            }
            MaintenanceCommand::ListLocalSafetySnapshots { reply } => {
                let res = self.handle_list_local_safety_snapshots().await;
                send_reply("list_local_safety_snapshots", reply, res);
            }
            MaintenanceCommand::RestoreLocalSafetySnapshot { id, reply } => {
                let res = self.handle_restore_local_safety_snapshot(id).await;
                send_reply("restore_local_safety_snapshot", reply, res);
            }
            MaintenanceCommand::UpdateWebDavSettings { webdav, reply } => {
                let res = self.handle_update_webdav_settings(webdav);
                send_reply("update_webdav_settings", reply, res);
            }
            MaintenanceCommand::TestWebDavConnection { webdav, reply } => {
                self.spawn_test_webdav_connection(webdav, reply);
            }
            MaintenanceCommand::WebDavBackupNow { passphrase, reply } => {
                self.spawn_webdav_backup_now(passphrase, reply);
            }
            MaintenanceCommand::WebDavListSnapshots { reply } => {
                self.spawn_webdav_list_snapshots(reply);
            }
            MaintenanceCommand::WebDavDeleteSnapshot { id, reply } => {
                self.spawn_webdav_delete_snapshot(id, reply);
            }
            MaintenanceCommand::PlanClientImport { client, dir, reply } => {
                let res = self.handle_plan_client_import(client, dir).await;
                send_reply("plan_client_import", reply, res);
            }
            MaintenanceCommand::ApplyClientImport { plan, parts, reply } => {
                let res = self.handle_apply_client_import(*plan, parts).await;
                send_reply("apply_client_import", reply, res);
            }
            MaintenanceCommand::GetAppDirectories { reply } => {
                let res = Ok(self.handle_get_app_directories());
                send_reply("get_app_directories", reply, res);
            }
            MaintenanceCommand::CheckForUpdates { reply } => {
                self.spawn_check_for_updates(false, reply);
            }
            MaintenanceCommand::DownloadUpdate { reply } => {
                self.spawn_download_update(reply);
            }
            MaintenanceCommand::CancelUpdateDownload { reply } => {
                self.handle_cancel_update_download();
                send_reply("cancel_update_download", reply, Ok(()));
            }
            MaintenanceCommand::InstallUpdate { reply } => {
                self.spawn_install_verification(reply);
            }
            MaintenanceCommand::BuildDiagnosticPreview { reply } => {
                let res = self.handle_build_diagnostic_preview().await;
                send_reply("build_diagnostic_preview", reply, res);
            }
            MaintenanceCommand::ExportDiagnosticBundle { output_path, reply } => {
                let res = self.handle_export_diagnostic_bundle(output_path).await;
                send_reply("export_diagnostic_bundle", reply, res);
            }
            MaintenanceCommand::TrimIdleMemory { reply } => {
                let res = Ok(self.handle_trim_idle_memory());
                send_reply("trim_idle_memory", reply, res);
            }
            MaintenanceCommand::Shutdown { reply } => {
                let res = self.handle_shutdown().await;
                send_reply("shutdown", reply, res);
                return true;
            }
            MaintenanceCommand::SessionEnding { reply } => {
                let res = self.handle_session_ending().await;
                send_reply("session_ending", reply, res);
                return true;
            }
        }
        false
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
            super::rule_files::update(&runtime, &files, &mut next);
            (next != *active).then_some(next)
        })
        .await
        {
            self.snapshots
                .publish_profiles(|p| p.compiled_rules = Some(Arc::new(updated)));
        }
    }

    pub(super) async fn handle_refresh_rules(&mut self) -> Result<RuleSnapshot, CoreError> {
        self.refresh_rule_files().await;
        let snapshot = self.kernel.fetch_rules().await?;
        self.snapshots.publish_activity(|activity| {
            activity.rules = Arc::new(snapshot.rules.clone());
            activity.rule_providers = Arc::new(snapshot.providers.clone());
        });
        Ok(snapshot)
    }

    pub(super) async fn handle_close_connection(
        &mut self,
        id: Option<String>,
    ) -> Result<(), CoreError> {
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

    pub(super) fn handle_clear_logs(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.logs = Arc::new(VecDeque::new());
        });
    }

    pub(super) fn handle_clear_closed_connections(&self) {
        self.snapshots.publish_activity(|activity| {
            activity.closed_connections = Arc::new(VecDeque::new());
        });
    }

    pub(super) async fn handle_export_logs_text(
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

    /// Marks any cached egress IP result on [`crate::RuntimeSlice`] as stale and advances the
    /// lookup epoch so any in-flight lookup started before this routing change also lands stale.
    pub(super) fn mark_exit_ip_stale(&mut self) {
        self.exit_ip_epoch = self.exit_ip_epoch.wrapping_add(1);
        let needs_publish = self
            .snapshots
            .snapshot()
            .runtime
            .exit_ip
            .as_ref()
            .is_some_and(|state| !state.stale);
        if needs_publish {
            self.snapshots.publish_runtime(|runtime| {
                if let Some(state) = runtime.exit_ip.as_mut() {
                    state.stale = true;
                }
            });
        }
    }

    pub(super) fn handle_lookup_exit_ip(
        &mut self,
        reply: Option<oneshot::Sender<Result<ExitIpInfo, CoreError>>>,
    ) {
        if self.exit_ip_in_flight {
            if let Some(tx) = reply {
                self.exit_ip_waiters.push(tx);
            }
            return;
        }

        self.exit_ip_in_flight = true;
        if let Some(tx) = reply {
            self.exit_ip_waiters.push(tx);
        }

        let rt = self.snapshots.snapshot().runtime.clone();
        let (proxy_port, proxy_auth, route) = if self.supervisor.is_running()
            && parse_proxy_mode(&self.syncable.proxy_mode) != ProxyMode::Direct
        {
            let auth = self.running_kernel_proxy().and_then(|(_, auth)| auth);
            let route = if rt.system_proxy_enabled || rt.tun_enabled {
                ExitIpRoute::Proxy
            } else {
                ExitIpRoute::PortOnly
            };
            (Some(self.syncable.mixed_port), auth, route)
        } else {
            (None, None, ExitIpRoute::Direct)
        };

        self.snapshots.publish_runtime(|runtime| {
            runtime.exit_ip_loading = true;
            runtime.exit_ip_error = None;
        });

        let epoch = self.exit_ip_epoch;
        let lookup = Arc::clone(&self.exit_ip_lookup);
        let cancel = self.shutdown_token.child_token();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let res = lookup
                .lookup_with_options(proxy_port, proxy_auth, cancel)
                .await
                .map(|mut info| {
                    info.via_proxy = proxy_port.is_some();
                    info.route = route;
                    info
                });
            let _ = internal_tx.send(InternalEvent::ExitIpLookupCompleted { epoch, result: res });
        });
    }

    pub(super) fn finish_lookup_exit_ip(
        &mut self,
        epoch: u64,
        result: Result<ExitIpInfo, CoreError>,
    ) {
        self.exit_ip_in_flight = false;
        let stale = epoch != self.exit_ip_epoch;

        let err_detail = result.as_ref().err().map(|err| match err {
            CoreError::ExitIp(msg) => msg.clone(),
            other => other.to_string(),
        });

        match &result {
            Ok(info) => {
                let state = crate::snapshot::ExitIpState {
                    info: info.clone(),
                    stale,
                };
                self.snapshots.publish_runtime(|runtime| {
                    runtime.exit_ip = Some(state);
                    runtime.exit_ip_loading = false;
                    runtime.exit_ip_error = None;
                });
            }
            Err(_) => {
                let detail = err_detail.clone().unwrap_or_default();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.exit_ip_loading = false;
                    runtime.exit_ip_error = Some(detail);
                });
            }
        }

        let waiters = std::mem::take(&mut self.exit_ip_waiters);
        for waiter in waiters {
            let reply_val = match &result {
                Ok(info) => Ok(info.clone()),
                Err(_) => Err(CoreError::ExitIp(err_detail.clone().unwrap_or_default())),
            };
            send_reply("lookup_exit_ip", Some(waiter), reply_val);
        }
    }

    pub(super) fn handle_set_theme_mode(&mut self, mode: String) -> Result<(), CoreError> {
        let normalized = mode.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "light" | "dark" | "system" => {}
            _ => {
                return Err(CoreError::Config(ConfigError::InvalidField {
                    field: "theme_mode",
                    value: mode,
                    reason: "expected one of \"light\", \"dark\", or \"system\"".into(),
                }));
            }
        }

        let mut sync = self.syncable.clone();
        sync.theme_mode = normalized;
        self.save_appearance(self.local.clone(), Some(sync))
    }

    pub(super) fn handle_set_theme_seed_color(
        &mut self,
        seed_argb: Option<u32>,
    ) -> Result<(), CoreError> {
        let mut sync = self.syncable.clone();
        sync.theme_seed_color = seed_argb;
        self.save_appearance(self.local.clone(), Some(sync))
    }

    pub(super) fn handle_set_locale(&mut self, locale: String) -> Result<(), CoreError> {
        let normalized = verve_config::normalize_locale(&locale)?;
        self.syncable.locale = normalized;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_auto_launch(&mut self, enabled: bool) -> Result<(), CoreError> {
        let backend = match &self.auto_launch_backend {
            Some(backend) if self.has_custom_auto_launch_backend => Arc::clone(backend),
            _ => {
                let resolved = default_auto_launch_backend(self.local.silent_start)?;
                self.auto_launch_backend = Some(Arc::clone(&resolved));
                resolved
            }
        };
        backend.set_enabled(enabled)?;

        self.local.auto_launch = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    /// Transactional Service Mode toggle:
    ///
    /// - Verifies `verve-service` reachability and version compatibility BEFORE persisting
    ///   `local.service_mode_enabled = true` or stopping a working Direct kernel.
    /// - If starting the kernel under Service mode fails, automatically rolls back
    ///   `service_mode_enabled = false`, disables TUN if unprivileged on Windows, and falls back
    ///   to Direct mode while publishing a clear `last_error`.
    pub(super) async fn handle_set_service_mode(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.cancel_boot_service_retry(true);
        self.bump_service_probe_epoch();
        if enabled {
            let probe = probe_service_status_detailed(
                self.config.service_ipc_client.clone(),
                self.resolve_kernel_binary(),
                self.load_service_receipt(),
            )
            .await;
            self.snapshots.publish_runtime(|runtime| {
                probe.apply_to_runtime(runtime);
            });
            match &probe.status {
                ServiceStatus::Available { .. } if !probe.needs_repair => {}
                ServiceStatus::Available { .. } => {
                    let err = CoreError::ServiceUnavailable {
                        kind: probe
                            .error_kind
                            .unwrap_or(crate::service_ipc::ServiceErrorKind::UnsupportedVersion),
                        detail: "verve-service version or policy mismatch detected; please repair or reinstall the service before enabling Service Mode"
                            .into(),
                    };
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                    return Err(err);
                }
                ServiceStatus::Unavailable { reason } => {
                    let detail = reason
                        .as_deref()
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default();
                    let err = CoreError::ServiceUnavailable {
                        kind: probe
                            .error_kind
                            .unwrap_or(crate::service_ipc::ServiceErrorKind::Unreachable),
                        detail: format!(
                            "verve-service is unavailable; please install or start the service first{detail}"
                        ),
                    };
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                    return Err(err);
                }
                ServiceStatus::Unknown => {
                    let err = CoreError::ServiceUnavailable {
                        kind: crate::service_ipc::ServiceErrorKind::Unreachable,
                        detail: "verve-service status is unknown; please verify service installation first"
                            .into(),
                    };
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                    return Err(err);
                }
            }
        }

        let prev_local = self.local.clone();
        let prev_syncable = self.syncable.clone();
        let mut disabled_unprivileged_tun = false;
        let requires_elevated_direct_tun =
            verve_sys::PlatformCapabilities::current().requires_elevated_direct_tun();

        // Guard against the unprivileged Direct TUN trap when switching Service -> Direct:
        // Direct Mihomo without Admin privileges cannot open Wintun, so disable TUN cleanly
        // before restarting in Direct Mode (rolling it back if Direct start fails).
        if !enabled
            && requires_elevated_direct_tun
            && self.syncable.tun_enabled
            && !is_process_elevated()
        {
            tracing::info!(
                "disabling unprivileged TUN mode while switching from Service Mode to Direct Mode"
            );
            self.syncable.tun_enabled = false;
            disabled_unprivileged_tun = true;
        }

        let want_service = enabled && self.config.service_ipc_client.is_some();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        let was_running = self
            .supervisor
            .refresh_running()
            .await
            .unwrap_or_else(|_| self.supervisor.is_running());

        if was_running && want_service != is_service {
            if let Err(err) = self.handle_stop_kernel().await {
                self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                return Err(err);
            }
            self.local.service_mode_enabled = enabled;
            self.sync_supervisor_kind(enabled);

            if let Err(start_err) = self.handle_start_kernel().await {
                if enabled {
                    tracing::warn!(
                        error = %start_err,
                        "starting kernel in Service Mode failed; rolling back to Direct Mode"
                    );
                    self.local.service_mode_enabled = false;
                    self.sync_supervisor_kind(false);

                    // Disable TUN when falling back to unprivileged Direct mode so Direct Mihomo
                    // can recover traffic cleanly.
                    if requires_elevated_direct_tun
                        && self.syncable.tun_enabled
                        && !is_process_elevated()
                    {
                        self.syncable.tun_enabled = false;
                        let _ = self.config_manager.save_syncable(&self.syncable);
                        self.snapshots.publish_settings(|settings| {
                            settings.syncable = self.syncable.clone();
                        });
                    }

                    let _ = self.config_manager.save_local(&self.local);
                    self.snapshots.publish_settings(|settings| {
                        settings.local = self.local.clone();
                    });
                    if let Err(fallback_err) = self.handle_start_kernel().await {
                        tracing::error!(
                            error = %fallback_err,
                            "Direct Mode fallback kernel start also failed after Service Mode rollback"
                        );
                        self.disable_os_sysproxy_best_effort("service_mode_fallback_failed")
                            .await;
                        self.clear_proxies_slice();
                    }
                    let msg = format!(
                        "Service Mode startup failed and fell back to Direct Mode: {start_err}"
                    );
                    let mut fault = crate::snapshot::RuntimeFault::from_core_error(&start_err);
                    fault.detail = Some(msg.clone());
                    self.snapshots
                        .publish_runtime(|r| r.set_kernel_fault(fault, msg));
                    return Err(start_err);
                }

                // Switching Service -> Direct failed; restore previous local + syncable (including
                // TUN) and restart the previously working Service kernel!
                tracing::warn!(
                    error = %start_err,
                    "starting kernel in Direct Mode failed; rolling back to Service Mode"
                );
                self.local = prev_local;
                self.syncable = prev_syncable;
                self.sync_supervisor_kind(self.local.service_mode_enabled);
                if let Err(recovery_err) = self.handle_start_kernel().await {
                    tracing::error!(
                        error = %recovery_err,
                        "Service Mode rollback kernel start also failed after Direct Mode switch failure"
                    );
                    self.disable_os_sysproxy_best_effort("direct_mode_rollback_failed")
                        .await;
                    self.clear_proxies_slice();
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.kernel_running = false;
                        runtime.kernel_pid = None;
                        runtime.kernel_version = None;
                        runtime.kernel_started_at_unix_secs = None;
                        runtime.system_proxy_enabled = false;
                        runtime.tun_enabled = false;
                    });
                }
                self.snapshots
                    .publish_runtime(|r| r.set_core_error(&start_err));
                return Err(start_err);
            }
        } else {
            self.local.service_mode_enabled = enabled;
            if !was_running && self.snapshots.snapshot().runtime.kernel_running {
                self.kernel_expected_running = false;
                self.snapshots.publish_runtime(|runtime| {
                    runtime.kernel_running = false;
                    runtime.kernel_pid = None;
                    runtime.kernel_version = None;
                    runtime.kernel_started_at_unix_secs = None;
                    runtime.tun_enabled = false;
                });
            }
            self.sync_supervisor_kind(enabled);
        }

        self.config_manager.save_local(&self.local)?;
        if disabled_unprivileged_tun {
            self.config_manager.save_syncable(&self.syncable)?;
            flush_dns_cache_best_effort("service_to_direct_disable_tun").await;
        }
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
            if disabled_unprivileged_tun {
                settings.syncable = self.syncable.clone();
            }
        });
        if disabled_unprivileged_tun || !enabled {
            self.snapshots.publish_runtime(|runtime| {
                if disabled_unprivileged_tun {
                    runtime.tun_enabled = false;
                }
                if !enabled
                    && matches!(
                        runtime.kernel_fault.as_ref().map(|f| &f.code),
                        Some(
                            crate::snapshot::RuntimeFaultCode::ServiceUnavailable { .. }
                                | crate::snapshot::RuntimeFaultCode::ServiceNeedsRepair { .. }
                        )
                    )
                {
                    runtime.clear_kernel_fault();
                }
            });
        }

        Ok(())
    }

    pub(super) fn handle_set_silent_start(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.silent_start = enabled;
        self.config_manager.save_local(&self.local)?;

        if self.local.auto_launch {
            let backend = match &self.auto_launch_backend {
                Some(backend) if self.has_custom_auto_launch_backend => Arc::clone(backend),
                _ => {
                    let resolved = default_auto_launch_backend(enabled)?;
                    self.auto_launch_backend = Some(Arc::clone(&resolved));
                    resolved
                }
            };
            if backend.is_disabled_by_os()? {
                tracing::info!(
                    "auto-launch is disabled in OS Task Manager (StartupApproved); skipping Run entry refresh on silent_start toggle"
                );
            } else {
                backend.set_enabled(true)?;
            }
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_confirm_on_exit(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.syncable.confirm_on_exit = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_auto_check_updates(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.auto_check_updates = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_ui_density(&mut self, density: String) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.ui_density = density;
        candidate.normalize_and_validate()?;
        self.save_appearance(candidate, None)
    }

    fn save_appearance(
        &mut self,
        local: verve_config::LocalMachineConfig,
        sync: Option<SyncableConfig>,
    ) -> Result<(), CoreError> {
        use verve_config::{SaveOutcome, SchemaDomain};
        let changed = local.ui_density != self.local.ui_density
            || local.high_contrast != self.local.high_contrast;
        let save_local = |value: &verve_config::LocalMachineConfig| match self
            .config_manager
            .save_local_checked(value)?
        {
            SaveOutcome::Saved => Ok(()),
            SaveOutcome::SkippedReadOnly => {
                Err(CoreError::InvalidInput("local.toml is read-only".into()))
            }
        };
        if sync.is_some() && self.config_manager.is_read_only(SchemaDomain::Syncable) {
            return Err(CoreError::InvalidInput("settings.toml is read-only".into()));
        }
        if changed {
            save_local(&local)?;
        }
        if let Some(sync) = sync {
            if let Err(error) = self.config_manager.save_syncable(&sync) {
                if changed {
                    save_local(&self.local)?;
                }
                return Err(error.into());
            }
            self.syncable = sync;
        }
        self.local = local;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_terminal_shell(
        &mut self,
        shell: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.terminal_shell = shell;
        candidate.normalize_and_validate()?;
        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_skipped_update_version(
        &mut self,
        version: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.skipped_update_version = version;
        candidate.normalize_and_validate()?;
        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    pub(super) fn handle_set_window_geometry(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(), CoreError> {
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidInput(
                "window width and height must be greater than 0".into(),
            ));
        }
        if self.local.window_width == Some(width) && self.local.window_height == Some(height) {
            return Ok(());
        }
        self.local.window_width = Some(width);
        self.local.window_height = Some(height);
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    pub(super) async fn handle_set_log_retention_days(
        &mut self,
        days: u32,
    ) -> Result<usize, CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_retention_days = days;
        candidate.normalize_and_validate()?;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        let manager = self.config_manager.clone();
        let deleted = tokio::task::spawn_blocking(move || manager.cleanup_expired_logs(days))
            .await
            .map_err(|_| CoreError::ChannelClosed)??;
        self.last_log_cleanup_unix_secs = Some(now_unix_secs());
        Ok(deleted)
    }

    pub(super) async fn handle_cleanup_logs_now(&mut self) -> Result<usize, CoreError> {
        let manager = self.config_manager.clone();
        let days = self.syncable.log_retention_days;
        let deleted = tokio::task::spawn_blocking(move || manager.cleanup_expired_logs(days))
            .await
            .map_err(|_| CoreError::ChannelClosed)??;
        self.last_log_cleanup_unix_secs = Some(now_unix_secs());
        Ok(deleted)
    }

    pub(super) fn check_due_log_cleanup(&mut self) {
        let days = self.syncable.log_retention_days;
        if days == 0 {
            return;
        }
        let now = now_unix_secs();
        let should_run = match self.last_log_cleanup_unix_secs {
            Some(last) => now.saturating_sub(last) >= 86_400,
            None => true,
        };
        if !should_run {
            return;
        }
        self.last_log_cleanup_unix_secs = Some(now);
        let manager = self.config_manager.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(err) = manager.cleanup_expired_logs(days) {
                tracing::warn!(error = %err, "scheduled log cleanup failed");
            }
        });
    }

    /// Starts an automatic release check once initial bootstrap settles and then every
    /// [`AUTO_UPDATE_CHECK_INTERVAL_SECS`] while Verve stays resident, unless automatic checks
    /// are disabled or an update is already being downloaded or installed.
    pub(super) fn schedule_due_update_check(&mut self) {
        if !self.is_initial_bootstrap_settled() {
            return;
        }
        if !self.config.auto_check_updates_on_boot || !self.local.auto_check_updates {
            return;
        }
        let now = now_unix_secs();
        let due = self
            .last_auto_update_check_unix_secs
            .is_none_or(|last| now.saturating_sub(last) >= AUTO_UPDATE_CHECK_INTERVAL_SECS);
        if !due {
            return;
        }
        let snap = self.snapshots.snapshot();
        if snap.runtime.update.stage.is_busy()
            || matches!(snap.runtime.update.stage, UpdateStage::Checking)
        {
            return;
        }
        self.last_auto_update_check_unix_secs = Some(now);
        self.spawn_check_for_updates(true, None);
    }

    /// Removes installers left in `runtime/updates` by earlier sessions (installed, abandoned
    /// or partially downloaded). Nothing is in flight at boot, so the whole directory is stale.
    pub(super) fn cleanup_stale_update_installers(&self) {
        let dir = self.config_manager.runtime_dir().join("updates");
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&dir) {
            Ok(()) => tracing::debug!(path = %dir.display(), "removed stale update installers"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "failed to remove stale update installers");
            }
        });
    }

    pub(super) fn current_webdav_unix_secs(&self) -> i64 {
        self.config
            .webdav_clock
            .as_ref()
            .map_or_else(now_unix_secs, |clock| clock())
    }

    fn webdav_failure_backoff_base_secs(&self) -> i64 {
        self.config
            .webdav_failure_backoff_base_override
            .unwrap_or(WEBDAV_FAILURE_BACKOFF_BASE_SECS)
            .max(1)
    }

    fn persist_webdav_sync_state(&self, now_unix: i64, write_fingerprint: bool) {
        let store = &self.state_store;
        if let Ok(json) = serde_json::to_string(&self.webdav_sync_state.meta)
            && let Err(err) = store.set_kv_meta(KV_META_WEBDAV_LAST_SYNC, &json, now_unix)
        {
            tracing::warn!(error = %err, "failed to persist kv_meta `{KV_META_WEBDAV_LAST_SYNC}`");
        }
        if write_fingerprint {
            match self.webdav_sync_state.last_fingerprint.as_deref() {
                Some(fp) => {
                    if let Err(err) = store.set_kv_meta(KV_META_WEBDAV_FINGERPRINT, fp, now_unix) {
                        tracing::warn!(
                            error = %err,
                            "failed to persist kv_meta `{KV_META_WEBDAV_FINGERPRINT}`"
                        );
                    }
                }
                None => {
                    if let Err(err) = store.delete_kv_meta(KV_META_WEBDAV_FINGERPRINT) {
                        tracing::warn!(
                            error = %err,
                            "failed to delete kv_meta `{KV_META_WEBDAV_FINGERPRINT}`"
                        );
                    }
                }
            }
        }
    }

    fn publish_webdav_sync_status(&self) {
        let status = self
            .webdav_sync_state
            .to_runtime_status(&self.local.webdav, self.webdav_failure_backoff_base_secs());
        self.snapshots.publish_runtime(|runtime| {
            runtime.webdav_sync_status = status;
        });
    }

    /// Schedules a non-blocking periodic WebDAV backup if enabled and due (respecting persisted
    /// `kv_meta` schedule timestamps, local fingerprint skip, and failure exponential backoff).
    pub(super) fn schedule_due_webdav_sync(&mut self) {
        if self.backup_busy() {
            return;
        }
        if !self.local.webdav.enabled {
            return;
        }
        let Some(mins) = self.local.webdav.auto_sync_interval_mins else {
            return;
        };
        if mins == 0 || self.local.webdav.backup_passphrase.is_empty() {
            return;
        }
        let now = self.current_webdav_unix_secs();
        let interval_secs = i64::from(mins).saturating_mul(60);
        if !self.webdav_sync_state.is_due(
            now,
            interval_secs,
            self.webdav_failure_backoff_base_secs(),
        ) {
            return;
        }
        self.spawn_webdav_backup_internal(true, None, None);
    }

    pub(super) async fn handle_export_local_backup(
        &mut self,
        dest_path: PathBuf,
        passphrase: String,
    ) -> Result<BackupMeta, CoreError> {
        let manager = self.config_manager.clone();
        let meta = tokio::task::spawn_blocking(move || {
            export_encrypted_archive_to_file(&manager, &passphrase, &dest_path)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        Ok(meta)
    }

    pub(super) async fn handle_list_local_safety_snapshots(
        &mut self,
    ) -> Result<Vec<LocalSafetySnapshot>, CoreError> {
        let manager = self.config_manager.clone();
        tokio::task::spawn_blocking(move || list_local_safety_snapshots(&manager))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
            .map_err(CoreError::from)
    }

    pub(super) async fn handle_restore_local_safety_snapshot(
        &mut self,
        id: String,
    ) -> Result<(), CoreError> {
        let manager = self.config_manager.clone();
        if self.backup_busy() {
            return Err(CoreError::InvalidInput(
                "backup or restore already running".into(),
            ));
        }
        let id_for_restore = id.clone();
        let restored = tokio::task::spawn_blocking(move || {
            restore_local_safety_snapshot(&manager, &id_for_restore)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        self.snapshots.publish_runtime(|runtime| {
            if runtime
                .latest_undo_restore_snapshot
                .as_ref()
                .is_some_and(|snap| snap.id == id)
            {
                runtime.latest_undo_restore_snapshot = None;
            }
        });
        self.apply_restored_syncable(restored).await
    }

    pub(super) fn handle_update_webdav_settings(
        &mut self,
        webdav: WebDavConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.webdav = webdav;
        candidate.normalize_and_validate()?;

        let endpoint_changed = self.local.webdav.url != candidate.webdav.url
            || self.local.webdav.remote_dir != candidate.webdav.remote_dir
            || self.local.webdav.username != candidate.webdav.username;
        let credentials_or_schedule_changed = endpoint_changed
            || self.local.webdav.password != candidate.webdav.password
            || self.local.webdav.backup_passphrase != candidate.webdav.backup_passphrase
            || self.local.webdav.enabled != candidate.webdav.enabled
            || self.local.webdav.auto_sync_interval_mins
                != candidate.webdav.auto_sync_interval_mins;

        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });

        let now = self.current_webdav_unix_secs();
        if endpoint_changed {
            self.webdav_sync_state.last_fingerprint = None;
            self.webdav_sync_state.meta.consecutive_failures = 0;
            self.webdav_sync_state.meta.last_error_redacted = None;
            if self.webdav_sync_state.meta.last_outcome == Some(WebDavSyncOutcome::Failed) {
                self.webdav_sync_state.meta.last_outcome = self
                    .webdav_sync_state
                    .meta
                    .last_success_unix_secs
                    .map(|_| WebDavSyncOutcome::Uploaded);
            }
            self.persist_webdav_sync_state(now, true);
        } else if credentials_or_schedule_changed
            && self.webdav_sync_state.meta.consecutive_failures > 0
        {
            self.webdav_sync_state.meta.consecutive_failures = 0;
            self.webdav_sync_state.meta.last_error_redacted = None;
            if self.webdav_sync_state.meta.last_outcome == Some(WebDavSyncOutcome::Failed) {
                self.webdav_sync_state.meta.last_outcome = self
                    .webdav_sync_state
                    .meta
                    .last_success_unix_secs
                    .map(|_| WebDavSyncOutcome::Uploaded);
            }
            self.persist_webdav_sync_state(now, false);
        }
        self.publish_webdav_sync_status();
        Ok(())
    }

    pub(super) fn spawn_test_webdav_connection(
        &self,
        mut webdav: WebDavConfig,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        if let Err(err) = webdav.normalize_and_validate() {
            send_reply("test_webdav_connection", reply, Err(err.into()));
            return;
        }
        let custom_backend = self.backup_backend.clone();
        let kernel_proxy = self.running_kernel_proxy();
        let direct_bypass_inputs = self.capture_webdav_direct_bypass_inputs(&webdav);
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let work = async move {
                if let Some(custom) = custom_backend {
                    let _ = custom.list_snapshots_boxed().await?;
                    return Ok(());
                }
                let direct_bypass = resolve_webdav_direct_bypass_async(direct_bypass_inputs).await;
                let backend = build_webdav_backend(&webdav, kernel_proxy.as_ref(), direct_bypass)?;
                backend.test_connection().await?;
                Ok(())
            };
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = work => res,
            };
            send_reply("test_webdav_connection", reply, res);
        });
    }

    /// Spawns encrypted archive creation & WebDAV upload off `run_loop` with single-flight guard.
    pub(super) fn spawn_webdav_backup_now(
        &mut self,
        passphrase: Option<String>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        self.spawn_webdav_backup_internal(false, passphrase, reply);
    }

    fn spawn_webdav_backup_internal(
        &mut self,
        automatic: bool,
        passphrase: Option<String>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        if self.backup_busy() {
            send_reply(
                "webdav_backup_now",
                reply,
                Err(CoreError::InvalidInput(
                    "a WebDAV backup or restore is already in progress".into(),
                )),
            );
            return;
        }
        let resolved_pass = match resolve_backup_passphrase(
            passphrase.as_deref(),
            &self.local.webdav.backup_passphrase,
        ) {
            Ok(pass) => pass,
            Err(err) => {
                if automatic {
                    self.finish_webdav_backup(true, Err(err), None);
                } else {
                    send_reply("webdav_backup_now", reply, Err(err));
                }
                return;
            }
        };
        let backend = match self.resolve_backup_backend() {
            Ok(backend) => backend,
            Err(err) => {
                if automatic {
                    self.finish_webdav_backup(true, Err(err), None);
                } else {
                    send_reply("webdav_backup_now", reply, Err(err));
                }
                return;
            }
        };

        self.webdav_backup_in_flight = true;
        self.snapshots.publish_runtime(|runtime| {
            runtime.webdav_backing_up = true;
        });

        let manager = self.config_manager.clone();
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let expected_fingerprint = automatic
            .then(|| self.webdav_sync_state.last_fingerprint.clone())
            .flatten();
        let kdf_params = self.config.webdav_kdf_params_override.unwrap_or_default();
        let created_at_override = self
            .config
            .webdav_clock
            .as_ref()
            .map(|clock| u64::try_from(clock().max(0)).unwrap_or(0));

        tokio::spawn(async move {
            enum PreparedBackup {
                SkippedUnchanged {
                    fingerprint: String,
                },
                Ready {
                    archive: Vec<u8>,
                    meta: BackupMeta,
                    fingerprint: String,
                },
            }

            let work = async move {
                let prepared =
                    tokio::task::spawn_blocking(move || -> Result<PreparedBackup, CoreError> {
                        if automatic && let Some(expected_fp) = expected_fingerprint.as_deref() {
                            let current_fp = syncable_fingerprint(&manager)?;
                            if current_fp == expected_fp {
                                return Ok(PreparedBackup::SkippedUnchanged {
                                    fingerprint: current_fp,
                                });
                            }
                        }
                        let (archive, meta, fingerprint) =
                            create_encrypted_archive_with_fingerprint(
                                &manager,
                                &resolved_pass,
                                kdf_params,
                                automatic,
                                created_at_override,
                            )?;
                        Ok(PreparedBackup::Ready {
                            archive,
                            meta,
                            fingerprint,
                        })
                    })
                    .await
                    .map_err(|_| CoreError::ChannelClosed)??;

                match prepared {
                    PreparedBackup::SkippedUnchanged { fingerprint } => {
                        Ok(WebDavBackupOutcome::SkippedUnchanged { fingerprint })
                    }
                    PreparedBackup::Ready {
                        archive,
                        meta,
                        fingerprint,
                    } => {
                        backend.push_snapshot_boxed(&archive, &meta).await?;
                        if automatic {
                            match backend.list_snapshots_boxed().await {
                                Ok(snapshots) => {
                                    let prune_ids = select_auto_snapshots_to_prune(
                                        &snapshots,
                                        KEEP_AUTO_SNAPSHOTS,
                                    );
                                    for old_id in prune_ids {
                                        if let Err(err) =
                                            backend.delete_snapshot_boxed(&old_id).await
                                        {
                                            tracing::warn!(
                                                snapshot_id = %old_id,
                                                error = %err,
                                                "best-effort WebDAV auto-snapshot retention delete failed"
                                            );
                                        }
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        error = %err,
                                        "best-effort WebDAV auto-snapshot retention list failed"
                                    );
                                }
                            }
                        }
                        Ok(WebDavBackupOutcome::Uploaded { meta, fingerprint })
                    }
                }
            };

            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = work => res,
            };

            let _ = tx.send(InternalEvent::WebDavBackup {
                automatic,
                outcome,
                reply,
            });
        });
    }

    pub(super) fn finish_webdav_backup(
        &mut self,
        automatic: bool,
        outcome: Result<WebDavBackupOutcome, CoreError>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        self.webdav_backup_in_flight = false;
        let now = self.current_webdav_unix_secs();

        match outcome {
            Ok(WebDavBackupOutcome::Uploaded { meta, fingerprint }) => {
                self.webdav_sync_state.meta.last_success_unix_secs = Some(now);
                self.webdav_sync_state.meta.last_attempt_unix_secs = Some(now);
                self.webdav_sync_state.meta.last_checked_unix_secs = Some(now);
                self.webdav_sync_state.meta.consecutive_failures = 0;
                self.webdav_sync_state.meta.last_error_redacted = None;
                self.webdav_sync_state.meta.last_outcome = Some(WebDavSyncOutcome::Uploaded);
                self.webdav_sync_state.last_fingerprint = Some(fingerprint);
                self.persist_webdav_sync_state(now, true);

                let status = self
                    .webdav_sync_state
                    .to_runtime_status(&self.local.webdav, self.webdav_failure_backoff_base_secs());
                self.snapshots.publish_runtime(|runtime| {
                    runtime.webdav_backing_up = false;
                    runtime.webdav_sync_status = status;
                });
                send_reply("webdav_backup_now", reply, Ok(meta));
            }
            Ok(WebDavBackupOutcome::SkippedUnchanged { fingerprint }) => {
                self.webdav_sync_state.meta.last_checked_unix_secs = Some(now);
                self.webdav_sync_state.meta.consecutive_failures = 0;
                self.webdav_sync_state.meta.last_error_redacted = None;
                self.webdav_sync_state.meta.last_outcome =
                    Some(WebDavSyncOutcome::SkippedUnchanged);
                self.webdav_sync_state.last_fingerprint = Some(fingerprint);
                self.persist_webdav_sync_state(now, false);

                let status = self
                    .webdav_sync_state
                    .to_runtime_status(&self.local.webdav, self.webdav_failure_backoff_base_secs());
                self.snapshots.publish_runtime(|runtime| {
                    runtime.webdav_backing_up = false;
                    runtime.webdav_sync_status = status;
                });
                debug_assert!(automatic && reply.is_none());
            }
            Err(CoreError::ChannelClosed) => {
                self.snapshots.publish_runtime(|runtime| {
                    runtime.webdav_backing_up = false;
                });
                send_reply("webdav_backup_now", reply, Err(CoreError::ChannelClosed));
            }
            Err(err) => {
                let redacted = truncate_utf8_bytes(
                    &crate::http::redact_urls_in_error_text(&err.to_string()),
                    MAX_WEBDAV_SYNC_ERROR_BYTES,
                );
                self.webdav_sync_state.meta.last_attempt_unix_secs = Some(now);
                if automatic {
                    self.webdav_sync_state.meta.consecutive_failures = self
                        .webdav_sync_state
                        .meta
                        .consecutive_failures
                        .saturating_add(1);
                }
                self.webdav_sync_state.meta.last_error_redacted = Some(redacted);
                self.webdav_sync_state.meta.last_outcome = Some(WebDavSyncOutcome::Failed);
                self.persist_webdav_sync_state(now, false);

                let status = self
                    .webdav_sync_state
                    .to_runtime_status(&self.local.webdav, self.webdav_failure_backoff_base_secs());
                self.snapshots.publish_runtime(|runtime| {
                    runtime.webdav_backing_up = false;
                    runtime.webdav_sync_status = status;
                });
                send_reply("webdav_backup_now", reply, Err(err));
            }
        }
    }

    pub(super) fn spawn_webdav_list_snapshots(
        &self,
        reply: Option<oneshot::Sender<Result<Vec<BackupMeta>, CoreError>>>,
    ) {
        let backend = match self.resolve_backup_backend() {
            Ok(backend) => backend,
            Err(err) => {
                send_reply("webdav_list_snapshots", reply, Err(err));
                return;
            }
        };
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = backend.list_snapshots_boxed() => res.map_err(CoreError::from),
            };
            send_reply("webdav_list_snapshots", reply, res);
        });
    }

    pub(super) fn spawn_webdav_delete_snapshot(
        &self,
        id: String,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let backend = match self.resolve_backup_backend() {
            Ok(backend) => backend,
            Err(err) => {
                send_reply("webdav_delete_snapshot", reply, Err(err));
                return;
            }
        };
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = backend.delete_snapshot_boxed(&id) => res.map_err(CoreError::from),
            };
            send_reply("webdav_delete_snapshot", reply, res);
        });
    }

    pub(super) fn handle_get_app_directories(&self) -> AppDirectories {
        AppDirectories {
            data_dir: self.config_manager.root_dir().to_path_buf(),
            logs_dir: self.config_manager.logs_dir(),
            runtime_dir: self.config_manager.runtime_dir(),
            profiles_dir: self.config_manager.profiles_dir(),
            overrides_dir: self.config_manager.overrides_dir(),
            backups_dir: self.config_manager.backups_dir(),
        }
    }

    /// Spawns GitHub release check off `run_loop` and merges the result back into `RuntimeSlice::update`.
    pub(super) fn spawn_check_for_updates(
        &mut self,
        automatic: bool,
        reply: Option<oneshot::Sender<Result<UpdateCheckResult, CoreError>>>,
    ) {
        if self.update_check_in_flight {
            if !automatic {
                send_reply(
                    "check_for_updates",
                    reply,
                    Err(CoreError::UpdateCheck(
                        "an update check is already in progress".into(),
                    )),
                );
            }
            return;
        }
        self.update_check_in_flight = true;
        self.snapshots.publish_runtime(|runtime| {
            if !runtime.update.stage.is_busy() {
                runtime.update.stage = UpdateStage::Checking;
            }
        });

        let portable = self.config.portable_mode;
        let checker = Arc::clone(&self.update_checker);
        let kernel_proxy = self.running_kernel_proxy();
        let tun_dns_lookup = self.capture_tun_direct_dns_lookup();
        let cancel = self.shutdown_token.child_token();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                checked = checker.check_latest_with_proxy(
                    env!("CARGO_PKG_VERSION"),
                    kernel_proxy,
                    direct_bypass,
                ) => checked.map(|mut release| {
                    if portable {
                        release.installer_asset = None;
                    }
                    release
                }),
            };
            let _ = internal_tx.send(InternalEvent::UpdateChecked {
                automatic,
                result,
                reply,
            });
        });
    }

    /// Spawns streaming download + SHA-256 verification of the matched NSIS installer off `run_loop`.
    pub(super) fn spawn_download_update(
        &mut self,
        reply: Option<oneshot::Sender<Result<PathBuf, CoreError>>>,
    ) {
        let snap = self.snapshots.snapshot();
        let Some(latest) = snap.runtime.update.latest.as_ref() else {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "check for updates before downloading".into(),
                )),
            );
            return;
        };
        if !latest.has_update {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "application is already up to date".into(),
                )),
            );
            return;
        }
        let Some(asset) = latest.installer_asset.clone() else {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "no Windows NSIS installer asset was published for this release".into(),
                )),
            );
            return;
        };

        self.installer_receipt = None;
        let (download_id, download_cancel) = self.begin_update_task();
        let total_hint = asset.size_bytes;
        self.snapshots.publish_runtime(|runtime| {
            runtime.update.stage = UpdateStage::Downloading {
                downloaded_bytes: 0,
                total_bytes: total_hint,
            };
        });

        let downloader = Arc::clone(&self.update_downloader);
        let kernel_proxy = self.running_kernel_proxy();
        let tun_dns_lookup = self.capture_tun_direct_dns_lookup();
        let dest_dir = self.config_manager.runtime_dir().join("updates");
        let snapshots = Arc::clone(&self.snapshots);
        let internal_tx = self.internal_tx.clone();

        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let progress_snapshots = Arc::clone(&snapshots);
            let progress_cancel = download_cancel.clone();
            let on_progress = Arc::new(move |progress: UpdateProgress| {
                if progress_cancel.is_cancelled() {
                    return;
                }
                progress_snapshots.publish_runtime(|runtime| {
                    if !progress_cancel.is_cancelled()
                        && matches!(runtime.update.stage, UpdateStage::Downloading { .. })
                    {
                        runtime.update.stage = UpdateStage::Downloading {
                            downloaded_bytes: progress.downloaded_bytes,
                            total_bytes: progress.total_bytes,
                        };
                    }
                });
            });

            let result = downloader
                .download_for_install(
                    &asset,
                    &dest_dir,
                    download_cancel.clone(),
                    on_progress,
                    kernel_proxy,
                    direct_bypass,
                )
                .await;
            let cancelled = download_cancel.is_cancelled();
            let _ = internal_tx.send(InternalEvent::UpdateDownloaded {
                download_id,
                cancelled,
                result,
                reply,
            });
        });
    }

    /// Cancels any active installer download task and restores the update stage.
    pub(super) fn handle_cancel_update_download(&mut self) {
        if let Some((_, token)) = self.active_update_download.take() {
            self.installer_receipt = None;
            token.cancel();
        }
        self.snapshots.publish_runtime(|runtime| {
            if matches!(
                runtime.update.stage,
                UpdateStage::Downloading { .. } | UpdateStage::Verifying
            ) {
                runtime.update.stage =
                    if runtime.update.latest.as_ref().is_some_and(|r| r.has_update) {
                        UpdateStage::Available
                    } else {
                        UpdateStage::Idle
                    };
            }
        });
    }

    fn begin_update_task(&mut self) -> (u64, tokio_util::sync::CancellationToken) {
        if let Some((_, prev_cancel)) = self.active_update_download.take() {
            prev_cancel.cancel();
        }
        let download_id = self.next_update_download_id;
        self.next_update_download_id = self.next_update_download_id.wrapping_add(1).max(1);
        let download_cancel = self.shutdown_token.child_token();
        self.active_update_download = Some((download_id, download_cancel.clone()));

        (download_id, download_cancel)
    }

    fn spawn_install_verification(
        &mut self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let snap = self.snapshots.snapshot();
        let Some(receipt) = self.installer_receipt.clone().filter(|receipt| {
            snap.runtime.update.ready_installer_path() == Some(receipt.path.as_path())
        }) else {
            send_reply(
                "install_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "no verified installer is ready to launch".into(),
                )),
            );
            return;
        };
        if self.service_maintenance.is_some() {
            send_reply("install_update", reply, Err(Self::installer_busy()));
            return;
        }
        let (id, cancel) = self.begin_update_task();
        self.snapshots
            .publish_runtime(|runtime| runtime.update.stage = UpdateStage::Verifying);
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || receipt.verify(&cancel))
                .await
                .unwrap_or(Err(CoreError::ChannelClosed));
            let _ =
                tx.send(crate::coordinator::InternalEvent::InstallerVerified { id, result, reply });
        });
    }

    fn installer_busy() -> CoreError {
        CoreError::UpdateCheck(
            "service maintenance in progress; retry installation when it completes".into(),
        )
    }

    pub(super) async fn finish_install_verification(
        &mut self,
        id: u64,
        result: Result<std::fs::File, CoreError>,
    ) -> Result<(), CoreError> {
        if !self
            .active_update_download
            .as_ref()
            .is_some_and(|(current, token)| *current == id && !token.is_cancelled())
        {
            return Err(CoreError::UpdateCheck(
                "update verification cancelled".into(),
            ));
        }
        self.active_update_download = None;
        let guard = result.inspect_err(|err| {
            self.installer_receipt = None;
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::Failed {
                    message: err.to_string(),
                };
            });
        })?;
        let installer_path = self
            .installer_receipt
            .as_ref()
            .ok_or(CoreError::ChannelClosed)?
            .path
            .clone();
        if self.service_maintenance.is_some() {
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::ReadyToInstall { installer_path }
            });
            return Err(Self::installer_busy());
        }
        self.installer_receipt = None;
        let snap = self.snapshots.snapshot();

        // Record pre-install runtime state so a failed installer launch (such as cancelled UAC)
        // can automatically restore the kernel and OS system proxy instead of leaving the user
        // offline.
        let was_running = self.supervisor.is_running()
            || self.kernel_expected_running
            || snap.runtime.kernel_running;
        let desired_sysproxy = self.syncable.system_proxy_enabled;

        // Gracefully restore OS system proxy and stop Mihomo before handing off to NSIS.
        self.reset_crash_recovery();
        let stopped = if self.supervisor.is_running() {
            self.handle_stop_kernel().await
        } else {
            self.disable_os_sysproxy_best_effort("install_update").await;
            Ok(())
        };

        let launched =
            stopped.and_then(|()| self.update_installer.launch_installer(&installer_path));
        drop(guard);
        if let Err(err) = launched {
            tracing::warn!(
                error = %err,
                was_running,
                desired_sysproxy,
                "update handoff failed; rolling back kernel and system proxy"
            );
            if was_running {
                let _ = self.supervisor.refresh_running().await;
                let kernel_restored = if self.supervisor.is_running()
                    && self.snapshots.snapshot().runtime.kernel_running
                {
                    true
                } else {
                    match self.handle_start_kernel().await {
                        Ok(pid) => {
                            tracing::info!(
                                pid,
                                "restored proxy kernel after update handoff failure"
                            );
                            true
                        }
                        Err(restart_err) => {
                            tracing::warn!(
                                error = %restart_err,
                                "failed to restore proxy kernel after update handoff failure"
                            );
                            self.disable_os_sysproxy_best_effort("install_update_rollback_failed")
                                .await;
                            false
                        }
                    }
                };
                if kernel_restored
                    && desired_sysproxy
                    && !self.sysproxy_applied
                    && let Err(proxy_err) = self.apply_os_sysproxy_enabled().await
                {
                    tracing::warn!(
                        error = %proxy_err,
                        "failed to restore OS system proxy after update handoff failure"
                    );
                }
            }

            let msg = err.to_string();
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::Failed { message: msg };
            });
            return Err(err);
        }
        self.snapshots.publish_runtime(|runtime| {
            runtime.update.stage = UpdateStage::Installing;
        });
        Ok(())
    }

    pub(super) async fn handle_reset_default_settings(
        &mut self,
        preserve_profiles: bool,
    ) -> Result<(), CoreError> {
        let mut next = SyncableConfig::default();
        if preserve_profiles {
            next.profiles = self.syncable.profiles.clone();
            next.active_profile_id = self.syncable.active_profile_id.clone();
            next.profile_web_page_urls = self.syncable.profile_web_page_urls.clone();
        } else {
            let old_profiles = self.syncable.profiles.clone();
            for entry in &old_profiles {
                let _ = self.config_manager.remove_profile_files(entry);
                let _ = self.state_store.remove_profile_metadata(&entry.id);
            }
            if self.supervisor.is_running() {
                let _ = self.handle_stop_kernel().await;
            }
        }

        if self.sysproxy_applied || self.sysproxy_manager.marker_path().exists() {
            let _ = self.disable_os_sysproxy().await;
        }

        self.config_manager.save_syncable(&next)?;
        self.apply_restored_syncable(next).await
    }

    fn capture_tun_direct_dns_lookup(&self) -> Option<DirectDnsLookup> {
        let snapshot = self.snapshots.snapshot();
        let runtime = &snapshot.runtime;
        let tun_active = self.supervisor.is_running()
            && (runtime.tun_enabled || (self.syncable.tun_enabled && runtime.tun_verifying));
        tun_active.then(|| make_kernel_dns_lookup(Arc::clone(&self.kernel)))
    }

    fn capture_webdav_direct_bypass_inputs(&self, cfg: &WebDavConfig) -> Option<DirectDnsLookup> {
        if cfg.use_proxy {
            return None;
        }
        self.capture_tun_direct_dns_lookup()
    }

    pub(super) fn resolve_backup_backend(&self) -> Result<Arc<dyn DynBackupBackend>, CoreError> {
        if let Some(ref custom) = self.backup_backend {
            return Ok(Arc::clone(custom));
        }
        let kernel_proxy = self.running_kernel_proxy();
        let direct_bypass = self
            .capture_webdav_direct_bypass_inputs(&self.local.webdav)
            .and_then(|dns_lookup| {
                verve_sys::discover_physical_outbound_addrs()
                    .preferred()
                    .map(|local_addr| WebDavDirectBypass {
                        local_addr,
                        dns_lookup: Some(dns_lookup),
                    })
            });
        let backend =
            build_webdav_backend(&self.local.webdav, kernel_proxy.as_ref(), direct_bypass)?;
        Ok(Arc::new(backend))
    }

    pub(super) async fn apply_restored_syncable(
        &mut self,
        restored: SyncableConfig,
    ) -> Result<(), CoreError> {
        let prev_ext_ctrl = self.syncable.external_controller.clone();
        let paused = super::history::reconcile(&self.config_manager, &self.state_store, &restored)?;
        self.syncable = restored;
        self.bindings.reconcile(&self.state_store, &self.syncable)?;
        self.manual_network_selection().await;

        let active_profile_name =
            self.syncable
                .active_profile_id
                .as_deref()
                .and_then(|active_id| {
                    self.syncable
                        .profiles
                        .iter()
                        .find(|entry| entry.id == active_id)
                        .map(|entry| entry.name.clone())
                });

        let running = self.supervisor.is_running();
        let valid_active_id = self
            .syncable
            .active_profile_id
            .clone()
            .filter(|active_id| self.syncable.profiles.iter().any(|p| p.id == *active_id));

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_profiles(|profiles| {
            profiles.compiled_rules = None;
            profiles.paused_subscription_ids = paused;
            profiles.profiles = self.syncable.profiles.clone();
            profiles.active_profile_id = self.syncable.active_profile_id.clone();
            profiles.global_merge_enabled = self.syncable.global_merge_enabled;
            profiles.global_script_enabled = self.syncable.global_script_enabled;
            profiles.quick_rules = self.syncable.effective_quick_rules(None);
        });
        let active_profile_has_dns_policy = super::overrides::detect_active_profile_dns_policy(
            &self.config_manager,
            &self.syncable,
        );
        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = parse_proxy_mode(&self.syncable.proxy_mode);
            runtime.mixed_port = self.syncable.mixed_port;
            runtime.system_proxy_enabled = self.sysproxy_applied;
            if !running {
                runtime.tun_enabled = false;
            }
            runtime.active_profile_id = self.syncable.active_profile_id.clone();
            runtime.active_profile_name = active_profile_name;
            runtime.active_profile_has_dns_policy = active_profile_has_dns_policy;
        });

        let new_secret = (self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty())
        .then(|| self.syncable.external_controller.secret.clone());

        match self.sync_hotkeys_with_os() {
            Ok(report) if !report.is_ok() => {
                tracing::warn!(
                    errors = ?report.errors,
                    "some global hotkeys could not be registered after config restore"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to re-sync global hotkeys after config restore");
            }
        }

        // Disable OS system proxy upfront if the restored config disables it so traffic is never
        // briefly routed through an unwanted proxy during kernel reload/restart.
        if !self.syncable.system_proxy_enabled
            && (self.sysproxy_applied || self.sysproxy_manager.marker_path().exists())
        {
            let _ = self.disable_os_sysproxy().await;
        }

        // Compare full `ExternalControllerConfig` (enabled, listen_addr, secret,
        // cors_allow_origins, cors_allow_private_network) because Mihomo binds controller & CORS
        // settings at process startup.
        let controller_changed = prev_ext_ctrl != self.syncable.external_controller;

        // Apply kernel reload/restart (or stop if restored backup has no active profile) BEFORE
        // re-pointing OS system proxy to the restored `mixed_port`!
        if running {
            if let Some(active_id) = valid_active_id {
                if controller_changed {
                    tracing::info!(
                        "external_controller changed during config restore; restarting kernel so restored controller settings take effect"
                    );
                    let _ = self.handle_restart_kernel().await?;
                } else {
                    let _ = self
                        .compile_reload_and_refresh_active(&active_id, Some(new_secret))
                        .await?;
                }
            } else {
                tracing::info!("restored backup has no active profile; stopping running kernel");
                self.kernel.set_secret(new_secret);
                let _ = self.handle_stop_kernel().await;
            }
        } else {
            self.kernel.set_secret(new_secret);
        }

        if self.syncable.system_proxy_enabled && self.supervisor.is_running() {
            if let Err(err) = self.apply_os_sysproxy_enabled().await {
                tracing::warn!(error = %err, "failed to re-apply system proxy after config restore");
            }
        } else if self.sysproxy_applied || self.sysproxy_manager.marker_path().exists() {
            let _ = self.disable_os_sysproxy().await;
        }

        Ok(())
    }

    fn capture_diagnostic_input(&self) -> DiagnosticBuildInput {
        let snap = self.snapshots.snapshot();
        DiagnosticBuildInput {
            syncable: self.syncable.clone(),
            local: self.local.clone(),
            runtime_dir: self.config_manager.runtime_dir(),
            logs_dir: self.config_manager.logs_dir(),
            takeover: crate::TakeoverDiagnostics::capture(
                &self.syncable,
                &snap.runtime,
                self.local.service_mode_enabled,
            ),
            kernel_version: snap.runtime.kernel_version.clone(),
            proxy_mode: snap.runtime.proxy_mode,
            mixed_port: snap.runtime.mixed_port,
            service_status: snap.runtime.service_status.clone(),
            active_profile_id: snap.runtime.active_profile_id.clone(),
            active_profile_name: snap.runtime.active_profile_name.clone(),
            has_control_endpoint: snap.runtime.control_endpoint.is_some(),
            active_connections_count: snap.activity.connections.len(),
            closed_connections_count: snap.activity.closed_connections.len(),
            rules_count: snap.activity.rules.len(),
            logs: (*snap.activity.logs).clone(),
            install_mode: install_mode_label(self.config.portable_mode),
            update_state: snap.runtime.update.clone(),
            profile_fetch_diagnostics: snap.profiles.last_fetch_diagnostics.clone(),
        }
    }

    pub(super) async fn handle_build_diagnostic_preview(
        &mut self,
    ) -> Result<DiagnosticPreview, CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || build_diagnostic_preview(input))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
    }

    pub(super) async fn handle_export_diagnostic_bundle(
        &mut self,
        output_path: PathBuf,
    ) -> Result<(), CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || {
            let crash_log = read_sanitized_latest_crash_log(&input);
            let preview = build_diagnostic_preview(input)?;
            let crash_ref = crash_log
                .as_ref()
                .map(|(name, body)| (name.as_str(), body.as_str()));
            write_diagnostic_bundle_zip(&preview, crash_ref, &output_path)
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

async fn resolve_webdav_direct_bypass_async(
    dns_lookup: Option<DirectDnsLookup>,
) -> Option<WebDavDirectBypass> {
    let dns_lookup = dns_lookup?;
    tokio::task::spawn_blocking(move || {
        verve_sys::discover_physical_outbound_addrs()
            .preferred()
            .map(|local_addr| WebDavDirectBypass {
                local_addr,
                dns_lookup: Some(dns_lookup),
            })
    })
    .await
    .ok()
    .flatten()
}

fn build_webdav_backend(
    cfg: &WebDavConfig,
    kernel_proxy: Option<&(String, Option<ProxyCredentials>)>,
    direct_bypass: Option<WebDavDirectBypass>,
) -> Result<WebDavBackend, CoreError> {
    if cfg.url.trim().is_empty() {
        return Err(CoreError::InvalidInput(
            "WebDAV server URL must be configured first".into(),
        ));
    }
    let proxy_url = if cfg.use_proxy {
        kernel_proxy.map(|(url, auth)| format_proxy_url_with_auth(url, auth.as_ref()))
    } else {
        None
    };
    let endpoint = WebDavEndpoint::new(
        cfg.url.clone(),
        cfg.username.clone(),
        cfg.password.clone(),
        cfg.remote_dir.clone(),
    )
    .with_proxy_url(proxy_url);
    Ok(WebDavBackend::new_with_direct_bypass(
        endpoint,
        direct_bypass,
    )?)
}

fn format_proxy_url_with_auth(proxy_url: &str, auth: Option<&ProxyCredentials>) -> String {
    let Some(creds) = auth else {
        return proxy_url.to_owned();
    };
    let Some((scheme, rest)) = proxy_url.split_once("://") else {
        return proxy_url.to_owned();
    };
    let user =
        percent_encoding::utf8_percent_encode(&creds.username, percent_encoding::NON_ALPHANUMERIC);
    let pass =
        percent_encoding::utf8_percent_encode(&creds.password, percent_encoding::NON_ALPHANUMERIC);
    format!("{scheme}://{user}:{pass}@{rest}")
}

pub(super) fn resolve_backup_passphrase(
    override_pass: Option<&str>,
    configured_pass: &str,
) -> Result<String, CoreError> {
    let chosen = override_pass
        .filter(|s| !s.is_empty())
        .unwrap_or(configured_pass);
    if chosen.is_empty() {
        return Err(CoreError::InvalidInput(
            "backup encryption passphrase must not be empty".into(),
        ));
    }
    Ok(chosen.to_owned())
}
