//! TUN activation, service promotion and device-specific settings.

use std::sync::Arc;

use verve_compiler::CompilerPipeline;
use verve_config::{LocalMachineConfig, SyncableConfig, TunConfig};
use verve_kernel::{KernelSupervisor, ProxyKernel};
use verve_sys::is_process_elevated;

use super::probe_service_status_detailed;
use crate::coordinator::AppCoordinator;
use crate::coordinator::lifecycle::flush_dns_cache_best_effort;
use crate::error::{CoreError, TunUnavailableReason};
use crate::snapshot::ServiceStatus;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Transactional TUN toggle with Windows privilege/service gating, automatic Direct->Service
    /// promotion when the privileged service is ready, best-effort OS DNS cache flush, and full
    /// rollback of `active.yaml`, `last_known_good.yaml`, `supervisor`, `local`, and `syncable`
    /// on failure.
    pub(in crate::coordinator) async fn handle_set_tun_enabled(
        &mut self,
        enabled: bool,
    ) -> Result<(), CoreError> {
        let prev_syncable = self.syncable.clone();
        let prev_local = self.local.clone();
        let mut candidate_local = self.local.clone();

        // Privilege gating on platforms where Direct Mode TUN requires OS elevation (e.g. Windows
        // Wintun): require either an available & compatible privileged service or elevated privileges.
        if enabled && verve_sys::PlatformCapabilities::current().requires_elevated_direct_tun() {
            let probe = probe_service_status_detailed(
                self.config.service_ipc_client.clone(),
                self.resolve_kernel_binary(),
                self.load_service_receipt(),
            )
            .await;
            let service_ready =
                matches!(probe.status, ServiceStatus::Available { .. }) && !probe.needs_repair;
            let elevated = is_process_elevated();

            if self.config.service_ipc_client.is_some() {
                self.snapshots.publish_runtime(|runtime| {
                    probe.apply_to_runtime(runtime);
                });
            }

            if !service_ready && !elevated {
                let reason = if probe.needs_repair {
                    TunUnavailableReason::ServiceNeedsRepair
                } else {
                    TunUnavailableReason::ServiceNotInstalled
                };
                return Err(CoreError::TunUnavailable(reason));
            }
            if service_ready && !candidate_local.service_mode_enabled {
                tracing::info!(
                    "privileged verve-service is ready, promoting Direct mode to Service mode for TUN"
                );
                candidate_local.service_mode_enabled = true;
            }
        }

        let switched_service_mode =
            candidate_local.service_mode_enabled != prev_local.service_mode_enabled;
        self.syncable.tun_enabled = enabled;
        self.local = candidate_local;

        if let Err(err) = self.apply_tun_candidate(&prev_syncable, &prev_local).await {
            self.syncable = prev_syncable;
            self.local = prev_local;
            self.sync_supervisor_kind(self.local.service_mode_enabled);
            return Err(err);
        }

        // Confirm the TUN device with the live kernel (waiting inline if the start/reload above
        // armed a startup grace window). If Mihomo could not create it, revert the intent so the
        // switch, tray and next start stay consistent, and surface an actionable error instead of
        // a fake ON state.
        if enabled && let Some(reason) = self.confirm_tun_enabled_blocking().await {
            self.syncable.tun_enabled = false;
            self.clear_tun_start_verification();
            if let Some(active_id) = self.syncable.active_profile_id.clone()
                && let Err(err) = self
                    .compile_reload_and_refresh_active(&active_id, None)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed to reload kernel without TUN after TUN device creation failed"
                );
            }
            self.config_manager.save_syncable(&self.syncable)?;
            if switched_service_mode {
                self.config_manager.save_local(&self.local)?;
            }
            self.snapshots.publish_runtime(|runtime| {
                runtime.tun_enabled = false;
                runtime.set_tun_fault(
                    crate::snapshot::RuntimeFault::from_tun_unavailable(reason),
                    reason.to_string(),
                );
            });
            self.snapshots.publish_settings(|settings| {
                settings.syncable = self.syncable.clone();
                if switched_service_mode {
                    settings.local = self.local.clone();
                }
            });
            return Err(CoreError::TunUnavailable(reason));
        }

        // Optional CVR coexistence policy: turn off OS system proxy when enabling TUN (only once
        // TUN is confirmed up, so traffic is never left without either capture path).
        if enabled && self.syncable.auto_disable_sysproxy_on_tun && self.sysproxy_applied {
            if let Err(err) = self.disable_os_sysproxy().await {
                tracing::warn!(
                    error = %err,
                    "failed to auto-disable system proxy when enabling TUN"
                );
            } else {
                self.syncable.system_proxy_enabled = false;
            }
        }

        self.config_manager.save_syncable(&self.syncable)?;
        if switched_service_mode {
            self.config_manager.save_local(&self.local)?;
        }

        self.snapshots.publish_runtime(|runtime| {
            runtime.clear_tun_fault();
        });
        self.publish_sysproxy_readback().await;
        if !enabled {
            self.clear_tun_start_verification();
            self.verify_live_tun_state_readback().await;
        }
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            if switched_service_mode {
                settings.local = self.local.clone();
            }
        });

        if self.supervisor.is_running()
            && self.syncable.auto_close_connections
            && enabled != prev_syncable.tun_enabled
        {
            if let Err(err) = self.kernel.close_connection(None).await {
                tracing::warn!(
                    error = %err,
                    "auto_close_connections after TUN toggle failed"
                );
            } else {
                self.snapshots.publish_activity(|activity| {
                    activity.connections = Arc::new(Vec::new());
                });
            }
        }

        flush_dns_cache_best_effort(if enabled {
            "tun_enabled"
        } else {
            "tun_disabled"
        })
        .await;
        self.mark_exit_ip_stale();

        Ok(())
    }

    async fn apply_tun_candidate(
        &mut self,
        prev_syncable: &SyncableConfig,
        prev_local: &LocalMachineConfig,
    ) -> Result<(), CoreError> {
        let Some(active_id) = self.syncable.active_profile_id.clone() else {
            self.sync_supervisor_kind(self.local.service_mode_enabled);
            return Ok(());
        };
        let want_service =
            self.local.service_mode_enabled && self.config.service_ipc_client.is_some();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        let _ = self.supervisor.refresh_running().await;
        if !self.supervisor.is_running() {
            self.sync_supervisor_kind(self.local.service_mode_enabled);
            self.compile_and_commit_profile(&active_id).await?;
            return Ok(());
        }
        if want_service == is_service {
            self.compile_reload_and_refresh_active(&active_id, None)
                .await?;
            return Ok(());
        }

        // Preflight without committing. The replacement kernel must preserve the single
        // last-known-good backup in case the new supervisor fails to start.
        self.preflight_compile_profile(&active_id).await?;
        self.stop_supervisor().await?;
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.tun_enabled = false;
        });
        self.sync_supervisor_kind(self.local.service_mode_enabled);
        if let Err(start_err) = self.handle_start_kernel().await {
            self.syncable = prev_syncable.clone();
            self.local = prev_local.clone();
            let runtime_dir = self.config_manager.runtime_dir();
            let _ = CompilerPipeline::restore_last_known_good(&runtime_dir).await;
            self.sync_supervisor_kind(prev_local.service_mode_enabled);
            if let Err(rollback_err) = self.handle_start_kernel().await {
                tracing::error!(error = %rollback_err, "failed to restart the previous kernel after a TUN supervisor switch");
                self.stop_after_network_rollback_failure("tun_switch_double_failure")
                    .await;
            }
            return Err(start_err);
        }
        Ok(())
    }

    /// Transactional TUN settings update: validates, reloads kernel (rolling back on error),
    /// and persists `settings.toml` + `local.toml` only on success.
    pub(in crate::coordinator) async fn handle_update_tun_settings(
        &mut self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.tun = tun;
        candidate_syncable.normalize_and_validate()?;

        let mut candidate_local = self.local.clone();
        candidate_local.tun_interface_name = tun_interface_name;
        candidate_local.normalize_and_validate()?;

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate_syncable);
        let prev_local = std::mem::replace(&mut self.local, candidate_local);

        if self.syncable.tun_enabled
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            self.local = prev_local;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.save_local(&self.local)?;

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            settings.local = self.local.clone();
        });

        Ok(())
    }
}
