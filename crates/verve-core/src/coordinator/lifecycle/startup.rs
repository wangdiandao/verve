//! Adopt a live process or start a new one, then publish the running kernel.

use verve_kernel::{ControlEndpoint, KernelError, KernelSupervisor, ProxyKernel};

use super::bootstrap::is_service_pipe_not_ready_kernel_error;
use super::{StartMode, clear_kernel_identity};
use crate::coordinator::ports::{
    precheck_external_controller_available, precheck_mixed_port_available,
};
use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::error::CoreError;
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::{KernelRecoveryState, ServiceStatus};

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Reconciles live supervisor state against `RuntimeSlice` before attempting a fresh start.
    ///
    /// - If `RuntimeSlice` already reports the kernel running, returns [`KernelError::AlreadyRunning`].
    /// - If the supervisor reports a live PID while `RuntimeSlice` reports stopped (for example an
    ///   already-running `verve-service` kernel after app restart), syncs the kernel control
    ///   endpoint and Bearer secret, reconciles/reloads current compiled `active.yaml` so runtime
    ///   config never diverges from `settings.toml`, and adopts the live process; or stops an
    ///   unresponsive orphan so a clean start can proceed.
    pub(super) async fn reconcile_existing_running_kernel(
        &mut self,
    ) -> Result<Option<u32>, CoreError> {
        let Some(pid) = self.supervisor.pid() else {
            return Ok(None);
        };

        if self.snapshots.snapshot().runtime.kernel_running {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning { pid }));
        }

        // Sync control-plane endpoint & secret with the adopted supervisor before probing.
        if let Some(raw_ep) = self.supervisor.ctrl_endpoint() {
            let adopted_ep = parse_control_endpoint(raw_ep);
            if adopted_ep != self.config.control_endpoint {
                tracing::info!(
                    old_endpoint = %self.config.control_endpoint.as_str_lossy(),
                    adopted_endpoint = %adopted_ep.as_str_lossy(),
                    "syncing kernel client endpoint with adopted supervisor endpoint"
                );
                self.config.control_endpoint = adopted_ep.clone();
            }
            self.kernel.set_endpoint(adopted_ep);
        }
        self.kernel.set_secret(self.expected_controller_secret());

        if self.kernel.fetch_proxies().await.is_ok() {
            tracing::info!(
                pid,
                "adopted live kernel process whose state was not yet reflected in RuntimeSlice"
            );
            // Reconcile/reload current compiled `active.yaml` so runtime config never diverges
            // from `settings.toml` after an app restart or crash recovery.
            if let Some(active_id) = self.syncable.active_profile_id.clone() {
                match self.compile_and_commit_profile(&active_id).await {
                    Ok((_profile, committed)) => {
                        if let Err(err) = self.reload_or_rollback_active(&committed).await {
                            tracing::warn!(
                                pid,
                                profile_id = %active_id,
                                error = %err,
                                "failed to reconcile adopted kernel with active.yaml; keeping live kernel"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            pid,
                            profile_id = %active_id,
                            error = %err,
                            "failed to compile active.yaml during kernel adoption reconciliation"
                        );
                        self.set_running_previous_revision(err.to_string());
                    }
                }
            }
            self.publish_kernel_running_and_sync(pid).await;
            return Ok(Some(pid));
        }

        tracing::warn!(
            pid,
            "detected unresponsive orphaned kernel process in supervisor; stopping before restart"
        );
        if let Err(err) = self.stop_supervisor().await {
            tracing::warn!(
                pid,
                error = %err,
                "failed to stop unresponsive orphaned kernel process"
            );
        }
        let _ = self.supervisor.refresh_running().await;
        if let Some(still_pid) = self.supervisor.pid() {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning {
                pid: still_pid,
            }));
        }

        Ok(None)
    }

    async fn publish_kernel_running_and_sync(&mut self, pid: u32) {
        let kernel_version = self.kernel.fetch_version().await.ok().flatten();
        let started_at = now_unix_secs();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));

        // Publish running state BEFORE non-fatal initial topology refresh so a transient proxy
        // fetch error can never leave an orphaned running kernel invisible to the UI.
        self.kernel_expected_running = true;
        self.watchdog_consecutive_ipc_failures = 0;
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = true;
            runtime.kernel_pid = Some(pid);
            runtime.kernel_version = kernel_version;
            runtime.kernel_started_at_unix_secs =
                runtime.kernel_started_at_unix_secs.or(Some(started_at));
            // A running kernel ends any pending crash recovery.
            runtime.kernel_recovery = KernelRecoveryState::Idle;
            runtime.control_endpoint = Some(self.config.control_endpoint.clone());
            if is_service {
                runtime.service_status = ServiceStatus::Available {
                    running_pid: Some(pid),
                };
                runtime.service_error_kind = None;
                runtime.service_needs_repair = false;
                runtime.set_service_last_exit_reason(None);
            }
            runtime.clear_kernel_fault();
        });

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            self.apply_saved_selections(&active_id).await;
        }
        if let Err(err) = self.refresh_proxies_internal().await {
            tracing::warn!(
                error = %err,
                "initial proxy topology refresh after kernel start failed (kernel remains running)"
            );
        }

        // Publish the TUN switch from Mihomo's live state rather than the configured intent, so a
        // device that could not be created (missing privileges, adapter conflict) never shows ON.
        // If Wintun/TUN is still coming up (common on Windows cold boot), arm a non-blocking grace
        // window instead of stalling system proxy takeover or emitting premature errors.
        self.begin_tun_start_verification().await;

        // Re-apply desired OS system proxy intent now that the kernel is ready to accept traffic.
        if self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
            && let Err(err) = self.apply_os_sysproxy_enabled().await
        {
            tracing::warn!(
                error = %err,
                "failed to apply desired system proxy after kernel start"
            );
            self.snapshots.publish_runtime(|r| r.set_core_error(&err));
        }
    }

    pub(super) async fn adopt_or_start_kernel(
        &mut self,
        mode: StartMode,
    ) -> Result<u32, CoreError> {
        self.bump_service_probe_epoch();
        let _ = self.supervisor.refresh_running().await;
        if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
            return Ok(adopted_pid);
        }

        self.sync_supervisor_kind(self.local.service_mode_enabled);

        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            let _ = self.supervisor.refresh_running().await;
            if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
                return Ok(adopted_pid);
            }
        }

        // Apply any `.pending` GeoData updates staged while Mihomo held live `mmap` locks.
        let _ = self.apply_pending_geo_updates_blocking().await;

        let resolution = self.resolve_kernel_binary_resolution();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution.clone();
        });
        let bin_path = resolution
            .into_path()
            .ok_or(CoreError::KernelBinaryNotFound)?;
        self.notify_binary_path_updated(&bin_path);

        // Precheck mixed_port (and IPv6 / external controller when enabled) before launching the
        // kernel so port conflicts produce an actionable error immediately instead of failing
        // obscurely inside Mihomo.
        if self.config.precheck_mixed_port {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            precheck_mixed_port_available(
                self.syncable.mixed_port,
                self.syncable.allow_lan,
                self.syncable.ipv6,
                service_mode,
            )
            .await?;
            if self.syncable.external_controller.enabled {
                precheck_external_controller_available(
                    &self.syncable.external_controller.listen_addr,
                    service_mode,
                )
                .await?;
            }
        }

        // Always recompile `active.yaml` fresh whenever an active profile is selected so changes
        // made while stopped (ports, secret, TUN, DNS, overrides, profile edits) are guaranteed
        // to be reflected before Mihomo boots.
        let active_path = if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            committed.active_path
        } else {
            let path = self.config_manager.runtime_dir().join("active.yaml");
            if !path.exists() {
                return Err(CoreError::NoActiveProfile);
            }
            path
        };

        // Always sync controller secret unconditionally (including `None` when cleared).
        self.kernel.set_secret(self.expected_controller_secret());
        self.kernel
            .set_endpoint(self.config.control_endpoint.clone());

        self.remove_stale_unix_socket();

        let runtime_dir = self.config_manager.runtime_dir();
        let pid = match self
            .supervisor
            .start(&bin_path, &runtime_dir, &active_path)
            .await
        {
            Ok(pid) => pid,
            Err(err) => {
                if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    if mode == StartMode::Bootstrap && is_service_pipe_not_ready_kernel_error(&err)
                    {
                        return Err(CoreError::Kernel(err));
                    }
                    let kind = ServiceErrorKind::from_kernel_error(&err);
                    let needs_repair = kind.needs_service_repair();
                    let reason = err.to_string();
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.service_error_kind = Some(kind);
                        runtime.service_needs_repair = needs_repair;
                        if matches!(
                            kind,
                            ServiceErrorKind::Unreachable
                                | ServiceErrorKind::Timeout
                                | ServiceErrorKind::UnsupportedVersion
                                | ServiceErrorKind::Unauthorized
                        ) {
                            runtime.service_status = ServiceStatus::Unavailable {
                                reason: Some(reason.clone()),
                            };
                        }
                    });
                }
                return Err(CoreError::Kernel(err));
            }
        };

        if let Err(err) = self.wait_for_control_plane().await {
            if let Err(stop_err) = self.stop_supervisor().await {
                tracing::warn!(
                    error = %stop_err,
                    "failed to stop kernel after startup control-plane failure"
                );
            }
            let _ = self.supervisor.refresh_running().await;
            self.remove_stale_unix_socket();
            self.clear_tun_start_verification();
            self.kernel_expected_running = false;
            self.snapshots.publish_runtime(|runtime| {
                clear_kernel_identity(runtime);
                runtime.set_core_error(&err);
            });
            return Err(err);
        }

        self.clear_running_previous_revision();
        self.bump_service_probe_epoch();
        self.publish_kernel_running_and_sync(pid).await;
        self.mark_exit_ip_stale();
        Ok(pid)
    }
}

fn parse_control_endpoint(raw: &str) -> ControlEndpoint {
    #[cfg(windows)]
    {
        ControlEndpoint::NamedPipe(raw.to_owned())
    }
    #[cfg(not(windows))]
    {
        if raw.starts_with(r"\\.\pipe\") {
            ControlEndpoint::NamedPipe(raw.to_owned())
        } else {
            ControlEndpoint::UnixSocket(std::path::PathBuf::from(raw))
        }
    }
}
