//! Service availability checks and transactional supervisor switching.

use verve_kernel::{KernelSupervisor, ProxyKernel};
use verve_sys::is_process_elevated;

use crate::coordinator::AppCoordinator;
use crate::coordinator::lifecycle::flush_dns_cache_best_effort;
use crate::coordinator::network::probe_service_status_detailed;
use crate::error::CoreError;
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::ServiceStatus;

impl<K: ProxyKernel> AppCoordinator<K> {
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
            self.require_compatible_service().await?;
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

    async fn require_compatible_service(&mut self) -> Result<(), CoreError> {
        let probe = probe_service_status_detailed(
            self.config.service_ipc_client.clone(),
            self.resolve_kernel_binary(),
            self.load_service_receipt(),
        )
        .await;
        self.snapshots.publish_runtime(|runtime| {
            probe.apply_to_runtime(runtime);
        });
        let err = match &probe.status {
            ServiceStatus::Available { .. } if !probe.needs_repair => return Ok(()),
            ServiceStatus::Available { .. } => CoreError::ServiceUnavailable {
                kind: probe
                    .error_kind
                    .unwrap_or(ServiceErrorKind::UnsupportedVersion),
                detail: concat!(
                    "verve-service version or policy mismatch detected; ",
                    "please repair or reinstall the service before enabling Service Mode"
                )
                .into(),
            },
            ServiceStatus::Unavailable { reason } => {
                let detail = reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                CoreError::ServiceUnavailable {
                    kind: probe.error_kind.unwrap_or(ServiceErrorKind::Unreachable),
                    detail: format!(
                        "verve-service is unavailable; please install or start the service first{detail}"
                    ),
                }
            }
            ServiceStatus::Unknown => CoreError::ServiceUnavailable {
                kind: ServiceErrorKind::Unreachable,
                detail: "verve-service status is unknown; please verify service installation first"
                    .into(),
            },
        };
        self.snapshots.publish_runtime(|r| r.set_core_error(&err));
        Err(err)
    }
}
