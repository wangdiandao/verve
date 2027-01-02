//! Kernel behavior settings and shared syncable configuration application.

use std::path::PathBuf;

use verve_config::SyncableConfig;
use verve_kernel::ProxyKernel;

use crate::coordinator::AppCoordinator;
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Apply validated syncable settings through the active profile before publishing.
    /// Callers decide whether the change affects the running kernel.
    pub(super) async fn apply_network_candidate(
        &mut self,
        candidate: SyncableConfig,
        requires_reload: bool,
    ) -> Result<(), CoreError> {
        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if requires_reload
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Keep traffic off a stopped kernel when neither the replacement nor its predecessor started.
    pub(super) async fn stop_after_network_rollback_failure(&mut self, reason: &'static str) {
        self.disable_os_sysproxy_best_effort(reason).await;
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

    /// Transactional kernel behavior settings update.
    pub(in crate::coordinator) async fn handle_update_kernel_settings(
        &mut self,
        log_level: String,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: String,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_level = log_level;
        candidate.unified_delay = unified_delay;
        candidate.auto_close_connections = auto_close_connections;
        candidate.default_delay_test_url = default_delay_test_url;
        candidate.default_delay_test_timeout_ms = default_delay_test_timeout_ms;
        candidate.normalize_and_validate()?;

        let requires_reload = candidate.log_level != self.syncable.log_level
            || candidate.unified_delay != self.syncable.unified_delay;

        self.apply_network_candidate(candidate, requires_reload)
            .await
    }

    /// Transactional `tcp-concurrent` toggle; hits Mihomo's `PATCH /configs` fast path without
    /// reloading or dropping active connections when the kernel is running.
    pub(in crate::coordinator) async fn handle_set_tcp_concurrent(
        &mut self,
        enabled: bool,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.tcp_concurrent = enabled;
        candidate.normalize_and_validate()?;

        let changed = candidate.tcp_concurrent != self.syncable.tcp_concurrent;
        self.apply_network_candidate(candidate, changed).await
    }

    /// Transactional domain sniffer mode update (`auto` / `on` / `off`); persists `sniffer_mode`
    /// while mirroring `dns.sniffer_enabled` for downgrade compatibility, and reloads the running
    /// kernel via `ApplyPlan::Reload`.
    pub(in crate::coordinator) async fn handle_set_sniffer_mode(
        &mut self,
        mode: verve_config::SnifferMode,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.set_sniffer_mode(mode);
        candidate.normalize_and_validate()?;

        let effective_changed =
            candidate.effective_sniffer_mode() != self.syncable.effective_sniffer_mode();
        self.apply_network_candidate(candidate, effective_changed)
            .await
    }

    /// Transactional `find-process-mode` update (`strict` / `always` / `off`); reloads the running
    /// kernel via `ApplyPlan::Reload` when changed.
    pub(in crate::coordinator) async fn handle_set_find_process_mode(
        &mut self,
        mode: String,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.find_process_mode = mode;
        candidate.normalize_and_validate()?;

        let changed = candidate.find_process_mode != self.syncable.find_process_mode;
        self.apply_network_candidate(candidate, changed).await
    }

    /// Validates and persists `local.mihomo_binary_path`, updates the live preflight binary
    /// path dynamically, and publishes updated `SettingsSlice` and `RuntimeSlice`.
    pub(super) fn handle_set_mihomo_binary_path(
        &mut self,
        binary_path: Option<PathBuf>,
    ) -> Result<(), CoreError> {
        let normalized = match binary_path {
            Some(raw) => {
                let trimmed = match raw.to_str() {
                    Some(s) => PathBuf::from(s.trim()),
                    None => raw,
                };
                if trimmed.as_os_str().is_empty() {
                    None
                } else {
                    if !trimmed.exists() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path does not exist: {}",
                            trimmed.display()
                        )));
                    }
                    if !trimmed.is_file() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path is not a file: {}",
                            trimmed.display()
                        )));
                    }
                    Some(trimmed)
                }
            }
            None => None,
        };

        let mut candidate = self.local.clone();
        candidate.mihomo_binary_path = normalized;
        candidate.normalize_and_validate()?;

        if matches!(
            self.config_manager.save_local_checked(&candidate)?,
            verve_config::SaveOutcome::SkippedReadOnly
        ) {
            return Err(CoreError::InvalidInput("local.toml is read-only".into()));
        }
        self.local = candidate;

        // Clear any previous startup/override path when resetting to auto-detect so discovery
        // evaluates sibling sidecar and system PATH freshly.
        if self.local.mihomo_binary_path.is_none() {
            self.config.kernel_binary_path = None;
        }

        let resolution = self.resolve_kernel_binary_resolution();
        if let Some(resolved) = resolution.path() {
            self.notify_binary_path_updated(resolved);
        } else {
            self.notify_binary_path_updated(std::path::Path::new("mihomo"));
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution;
        });
        self.bump_service_probe_epoch();
        self.spawn_service_probe();
        Ok(())
    }

    pub(super) fn handle_set_geo_auto_update_interval_days(
        &mut self,
        days: u32,
    ) -> Result<(), CoreError> {
        let normalized = verve_config::normalize_geo_auto_update_interval_days(days)?;
        if self.syncable.geo_auto_update_interval_days == normalized {
            return Ok(());
        }
        let mut candidate = self.syncable.clone();
        candidate.geo_auto_update_interval_days = normalized;
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }
}
