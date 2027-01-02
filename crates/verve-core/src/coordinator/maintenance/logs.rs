//! Log retention preferences and manual or daily cleanup.

use verve_kernel::ProxyKernel;

use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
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

        self.cleanup_logs(days).await
    }

    pub(super) async fn handle_cleanup_logs_now(&mut self) -> Result<usize, CoreError> {
        self.cleanup_logs(self.syncable.log_retention_days).await
    }

    async fn cleanup_logs(&mut self, days: u32) -> Result<usize, CoreError> {
        let manager = self.config_manager.clone();
        let deleted = tokio::task::spawn_blocking(move || manager.cleanup_expired_logs(days))
            .await
            .map_err(|_| CoreError::ChannelClosed)??;
        self.last_log_cleanup_unix_secs = Some(now_unix_secs());
        Ok(deleted)
    }

    pub(in crate::coordinator) fn check_due_log_cleanup(&mut self) {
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
}
