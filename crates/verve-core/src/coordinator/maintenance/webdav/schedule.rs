//! WebDAV scheduling, persisted state and completion handling.

use super::WebDavBackupOutcome;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use verve_config::{
    KV_META_WEBDAV_FINGERPRINT, KV_META_WEBDAV_LAST_SYNC, StateStore, WebDavConfig,
};
use verve_kernel::ProxyKernel;
use verve_sync::BackupMeta;

use crate::coordinator::{AppCoordinator, now_unix_secs, send_reply};
use crate::error::CoreError;
use crate::snapshot::{WebDavSyncOutcome, WebDavSyncStatus};

/// Base exponential backoff delay after a failed scheduled WebDAV auto-sync (5 minutes).
pub(in crate::coordinator) const WEBDAV_FAILURE_BACKOFF_BASE_SECS: i64 = 5 * 60;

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

/// Computes bounded exponential backoff in seconds: `min(interval_secs, base_secs * 2^(n-1))`.
pub(in crate::coordinator) fn webdav_failure_backoff_secs(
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
    pub(super) fn last_fingerprint(&self) -> Option<String> {
        self.last_fingerprint.clone()
    }

    fn reset_failure(&mut self, endpoint_changed: bool) {
        if endpoint_changed {
            self.last_fingerprint = None;
        }
        self.meta.consecutive_failures = 0;
        self.meta.last_error_redacted = None;
        if self.meta.last_outcome == Some(WebDavSyncOutcome::Failed) {
            self.meta.last_outcome = self
                .meta
                .last_success_unix_secs
                .map(|_| WebDavSyncOutcome::Uploaded);
        }
    }

    fn record_check(&mut self, now: i64, fingerprint: String, outcome: WebDavSyncOutcome) {
        if outcome == WebDavSyncOutcome::Uploaded {
            self.meta.last_success_unix_secs = Some(now);
            self.meta.last_attempt_unix_secs = Some(now);
        }
        self.meta.last_checked_unix_secs = Some(now);
        self.meta.consecutive_failures = 0;
        self.meta.last_error_redacted = None;
        self.meta.last_outcome = Some(outcome);
        self.last_fingerprint = Some(fingerprint);
    }

    fn record_failure(&mut self, now: i64, automatic: bool, err: &CoreError) {
        self.meta.last_attempt_unix_secs = Some(now);
        if automatic {
            self.meta.consecutive_failures = self.meta.consecutive_failures.saturating_add(1);
        }
        self.meta.last_error_redacted = Some(truncate_utf8_bytes(
            &crate::http::redact_urls_in_error_text(&err.to_string()),
            MAX_WEBDAV_SYNC_ERROR_BYTES,
        ));
        self.meta.last_outcome = Some(WebDavSyncOutcome::Failed);
    }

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

    pub(in crate::coordinator) fn to_runtime_status(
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

pub(in crate::coordinator) fn load_webdav_sync_state(
    store: &StateStore,
) -> WebDavSyncScheduleState {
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
    pub(in crate::coordinator) fn current_webdav_unix_secs(&self) -> i64 {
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
    pub(in crate::coordinator) fn schedule_due_webdav_sync(&mut self) {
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

    pub(in crate::coordinator::maintenance) fn handle_update_webdav_settings(
        &mut self,
        webdav: WebDavConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.webdav = webdav;
        candidate.normalize_and_validate()?;

        let endpoint_changed = self.local.webdav.url != candidate.webdav.url
            || self.local.webdav.remote_dir != candidate.webdav.remote_dir
            || self.local.webdav.username != candidate.webdav.username;
        let credentials_or_schedule_changed = self.local.webdav.password
            != candidate.webdav.password
            || self.local.webdav.backup_passphrase != candidate.webdav.backup_passphrase
            || self.local.webdav.enabled != candidate.webdav.enabled
            || self.local.webdav.auto_sync_interval_mins
                != candidate.webdav.auto_sync_interval_mins;

        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });

        if endpoint_changed
            || (credentials_or_schedule_changed
                && self.webdav_sync_state.meta.consecutive_failures > 0)
        {
            self.webdav_sync_state.reset_failure(endpoint_changed);
            self.persist_webdav_sync_state(self.current_webdav_unix_secs(), endpoint_changed);
        }
        self.publish_webdav_sync_status();
        Ok(())
    }

    pub(in crate::coordinator) fn finish_webdav_backup(
        &mut self,
        automatic: bool,
        outcome: Result<WebDavBackupOutcome, CoreError>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        self.webdav_backup_in_flight = false;
        let now = self.current_webdav_unix_secs();

        let uploaded = matches!(outcome, Ok(WebDavBackupOutcome::Uploaded { .. }));
        let result = match outcome {
            Ok(WebDavBackupOutcome::Uploaded { meta, fingerprint }) => {
                self.webdav_sync_state
                    .record_check(now, fingerprint, WebDavSyncOutcome::Uploaded);
                Some(Ok(meta))
            }
            Ok(WebDavBackupOutcome::SkippedUnchanged { fingerprint }) => {
                debug_assert!(automatic && reply.is_none());
                self.webdav_sync_state.record_check(
                    now,
                    fingerprint,
                    WebDavSyncOutcome::SkippedUnchanged,
                );
                None
            }
            Err(CoreError::ChannelClosed) => {
                self.snapshots
                    .publish_runtime(|runtime| runtime.webdav_backing_up = false);
                send_reply("webdav_backup_now", reply, Err(CoreError::ChannelClosed));
                return;
            }
            Err(err) => {
                self.webdav_sync_state.record_failure(now, automatic, &err);
                Some(Err(err))
            }
        };
        self.persist_webdav_sync_state(now, uploaded);
        let status = self
            .webdav_sync_state
            .to_runtime_status(&self.local.webdav, self.webdav_failure_backoff_base_secs());
        self.snapshots.publish_runtime(|runtime| {
            runtime.webdav_backing_up = false;
            runtime.webdav_sync_status = status;
        });
        if let Some(result) = result {
            send_reply("webdav_backup_now", reply, result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_check_preserves_upload_time_and_resets_automatic_backoff() {
        let mut state = WebDavSyncScheduleState::default();
        let error = CoreError::InvalidInput("offline".into());
        state.record_check(10, "a".into(), WebDavSyncOutcome::Uploaded);
        state.record_failure(20, false, &error);
        assert_eq!(state.meta.consecutive_failures, 0);
        state.record_failure(30, true, &error);
        assert_eq!(state.meta.consecutive_failures, 1);
        assert!(!state.is_due(34, 60, 5));
        assert!(state.is_due(35, 60, 5));
        state.record_check(35, "a".into(), WebDavSyncOutcome::SkippedUnchanged);
        assert_eq!(state.meta.last_success_unix_secs, Some(10));
        assert_eq!(state.meta.last_attempt_unix_secs, Some(30));
        assert_eq!(state.meta.last_error_redacted, None);
        assert!(!state.is_due(94, 60, 5));
        assert!(state.is_due(95, 60, 5));
    }

    #[test]
    fn resetting_failures_drops_the_fingerprint_only_for_a_new_destination() {
        let mut state = WebDavSyncScheduleState::default();
        state.record_check(10, "a".into(), WebDavSyncOutcome::Uploaded);
        for changed in [false, true] {
            state.record_failure(20, true, &CoreError::InvalidInput("offline".into()));
            state.reset_failure(changed);
            assert_eq!(state.last_fingerprint.as_deref(), (!changed).then_some("a"));
            assert_eq!(state.meta.consecutive_failures, 0);
            assert_eq!(state.meta.last_error_redacted, None);
            assert_eq!(state.meta.last_outcome, Some(WebDavSyncOutcome::Uploaded));
        }
    }
}
