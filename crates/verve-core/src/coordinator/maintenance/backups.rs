//! Local encrypted archives, safety snapshots and applying restored settings.

use std::path::PathBuf;

use verve_config::SyncableConfig;
use verve_kernel::ProxyKernel;
use verve_sync::{
    BackupMeta, LocalSafetySnapshot, export_encrypted_archive_to_file, list_local_safety_snapshots,
    restore_local_safety_snapshot,
};

use crate::coordinator::{AppCoordinator, parse_proxy_mode};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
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

    pub(in crate::coordinator) async fn handle_restore_local_safety_snapshot(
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

    pub(in crate::coordinator) async fn apply_restored_syncable(
        &mut self,
        restored: SyncableConfig,
    ) -> Result<(), CoreError> {
        let prev_ext_ctrl = self.syncable.external_controller.clone();
        let paused = crate::coordinator::history::reconcile(
            &self.config_manager,
            &self.state_store,
            &restored,
        )?;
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
        let active_profile_has_dns_policy =
            crate::coordinator::overrides::detect_active_profile_dns_policy(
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
}

pub(in crate::coordinator) fn resolve_backup_passphrase(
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
