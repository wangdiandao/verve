//! Inbound port preflight and external controller restart with rollback.

use verve_compiler::CompilerPipeline;
use verve_config::ExternalControllerConfig;
use verve_kernel::{KernelSupervisor, ProxyKernel};

use crate::coordinator::AppCoordinator;
use crate::coordinator::ports::{
    precheck_external_controller_available, precheck_mixed_port_available,
    precheck_mixed_port_ipv6_only,
};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Transactional inbound network update with `mixed_port` / `allow_lan` / IPv6 conflict
    /// precheck and rollback.
    pub(in crate::coordinator) async fn handle_update_network_settings(
        &mut self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.mixed_port = mixed_port;
        candidate.allow_lan = allow_lan;
        candidate.ipv6 = ipv6;
        candidate.system_proxy_bypass = system_proxy_bypass
            .into_iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();
        candidate.normalize_and_validate()?;

        let port_changed = candidate.mixed_port != self.syncable.mixed_port;
        let allow_lan_widened = !self.syncable.allow_lan && candidate.allow_lan;
        let ipv6_enabled = !self.syncable.ipv6 && candidate.ipv6;
        if (port_changed || allow_lan_widened || ipv6_enabled) && self.config.precheck_mixed_port {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            if port_changed || allow_lan_widened {
                precheck_mixed_port_available(
                    candidate.mixed_port,
                    candidate.allow_lan,
                    candidate.ipv6,
                    service_mode,
                )
                .await?;
            } else {
                precheck_mixed_port_ipv6_only(
                    candidate.mixed_port,
                    candidate.allow_lan,
                    service_mode,
                )
                .await?;
            }
        }

        self.apply_network_candidate(candidate, true).await?;
        self.snapshots.publish_runtime(|runtime| {
            runtime.mixed_port = self.syncable.mixed_port;
        });
        self.publish_bypass_diagnostics();

        if self.sysproxy_applied {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }

    /// Transactional external TCP controller settings update.
    ///
    /// Mihomo binds `external-controller` and `secret` at process startup rather than reliably
    /// re-binding them via `PUT /configs?force=true`, so when the kernel is running this compiles
    /// and preflight-validates first, then performs a full kernel restart (rolling back on error).
    pub(super) async fn handle_update_external_controller_settings(
        &mut self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.external_controller = config;
        candidate.normalize_and_validate()?;

        let addr_needs_precheck = candidate.external_controller.enabled
            && self.config.precheck_mixed_port
            && (!self.syncable.external_controller.enabled
                || candidate.external_controller.listen_addr
                    != self.syncable.external_controller.listen_addr
                || !self.supervisor.is_running());
        if addr_needs_precheck {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            precheck_external_controller_available(
                &candidate.external_controller.listen_addr,
                service_mode,
            )
            .await?;
        }

        let prev_secret = self.expected_controller_secret();
        let new_secret = (candidate.external_controller.enabled
            && !candidate.external_controller.secret.is_empty())
        .then(|| candidate.external_controller.secret.clone());

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            // Preflight without committing so `handle_restart_kernel` -> `handle_start_kernel`
            // performs the single authoritative commit and preserves the pre-change backup in
            // `last_known_good.yaml`.
            if let Err(err) = self.preflight_compile_profile(&active_id).await {
                self.syncable = prev_syncable;
                return Err(err);
            }

            let restart_res = self.handle_restart_kernel().await;
            if let Err(err) = restart_res {
                self.syncable = prev_syncable;
                self.kernel.set_secret(prev_secret);
                let runtime_dir = self.config_manager.runtime_dir();
                let _ = CompilerPipeline::restore_last_known_good(&runtime_dir).await;
                if let Err(rollback_err) = self.handle_start_kernel().await {
                    tracing::error!(
                        error = %rollback_err,
                        "rollback kernel start failed after external-controller restart failure"
                    );
                    self.stop_after_network_rollback_failure("ext_ctrl_rollback_failed")
                        .await;
                }
                return Err(err);
            }
        } else {
            self.kernel.set_secret(new_secret);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }
}
