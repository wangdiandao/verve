//! Distinguish supervisor IPC failures from confirmed kernel loss and initiate recovery.

use std::time::Duration;

use verve_kernel::{KernelSupervisor, ProxyKernel};

use super::{clear_stopped_runtime, flush_dns_cache_best_effort};
use crate::coordinator::AppCoordinator;
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::ServiceStatus;

/// Number of consecutive watchdog supervisor IPC failures (with unresponsive Mihomo control plane)
/// before confirming kernel/service loss and disabling OS System Proxy.
const WATCHDOG_IPC_FAILURE_THRESHOLD: u32 = 3;

/// Per-probe fallback timeout when checking Mihomo's control plane during a service IPC hiccup.
const WATCHDOG_CONTROL_PLANE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Periodic watchdog detecting unexpected kernel crashes/exits or lost service connections.
    ///
    /// Immediately disables/restores OS system proxy if applied so user internet is never
    /// blackholed against a dead local port, while preserving desired `syncable.system_proxy_enabled`.
    pub(in crate::coordinator) async fn check_kernel_liveness(&mut self) {
        if !self.kernel_expected_running {
            return;
        }
        if self.service_maintenance.is_some()
            && matches!(self.supervisor, KernelSupervisor::Service(_))
        {
            // The privileged service is being installed/repaired/uninstalled: a dropped service
            // connection or kernel is expected and handled when maintenance finishes.
            return;
        }
        match self.supervisor.refresh_running().await {
            Ok(true) => {
                self.watchdog_consecutive_ipc_failures = 0;
            }
            Ok(false) => {
                self.watchdog_consecutive_ipc_failures = 0;
                let stderr = self.supervisor.refresh_stderr_tail(10).await;
                let crash_msg = if stderr.is_empty() {
                    "proxy kernel exited unexpectedly".to_owned()
                } else {
                    format!("proxy kernel exited unexpectedly: {}", stderr.join(" | "))
                };
                tracing::error!(detail = %crash_msg, "live kernel crash watchdog triggered");
                self.handle_confirmed_kernel_loss(crash_msg, None).await;
            }
            Err(err) => {
                self.watchdog_consecutive_ipc_failures =
                    self.watchdog_consecutive_ipc_failures.saturating_add(1);
                let failures = self.watchdog_consecutive_ipc_failures;
                let err_str = err.to_string();
                let kind = ServiceErrorKind::from_kernel_error(&err);
                tracing::warn!(
                    consecutive_failures = failures,
                    threshold = WATCHDOG_IPC_FAILURE_THRESHOLD,
                    error = %err_str,
                    "failed to query supervisor liveness during crash watchdog tick"
                );

                // Fallback control-plane check (matching CVR monitor_owner): if Mihomo itself
                // still answers `/version`, treat the IPC error as a transient service hiccup and
                // preserve the working proxy instead of killing active connections.
                let mihomo_alive = matches!(
                    tokio::time::timeout(
                        WATCHDOG_CONTROL_PLANE_PROBE_TIMEOUT,
                        self.kernel.fetch_version(),
                    )
                    .await,
                    Ok(Ok(_))
                );
                if mihomo_alive {
                    tracing::warn!(
                        consecutive_failures = failures,
                        "service IPC failed but Mihomo control plane is still responsive; preserving proxy"
                    );
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.service_status = ServiceStatus::Unavailable {
                            reason: Some(err_str),
                        };
                        runtime.service_error_kind = Some(kind);
                        runtime.service_needs_repair = kind.needs_service_repair();
                    });
                    return;
                }

                if failures < WATCHDOG_IPC_FAILURE_THRESHOLD {
                    return;
                }

                let loss_msg = format!(
                    "privileged service connection lost after {failures} consecutive checks: {err_str}"
                );
                tracing::error!(detail = %loss_msg, "watchdog confirmed service/kernel loss");
                self.handle_confirmed_kernel_loss(loss_msg, Some((kind, err_str)))
                    .await;
            }
        }
    }

    pub(in crate::coordinator) async fn handle_confirmed_kernel_loss(
        &mut self,
        loss_msg: String,
        service_failure: Option<(ServiceErrorKind, String)>,
    ) {
        let was_tun_active = self.snapshots.snapshot().runtime.tun_enabled;
        self.stop_kernel_monitoring();

        self.disable_os_sysproxy_best_effort("watchdog_kernel_loss")
            .await;
        self.remove_stale_unix_socket();
        self.clear_proxies_slice();
        self.clear_live_telemetry_rates();
        self.mark_exit_ip_stale();

        self.snapshots.publish_runtime(|runtime| {
            clear_stopped_runtime(runtime);
            if let Some((kind, reason)) = service_failure {
                runtime.service_status = ServiceStatus::Unavailable {
                    reason: Some(reason),
                };
                runtime.service_error_kind = Some(kind);
                runtime.service_needs_repair = kind.needs_service_repair();
            } else if matches!(runtime.service_status, ServiceStatus::Available { .. }) {
                runtime.service_status = ServiceStatus::Available { running_pid: None };
            }
            runtime.set_fault(
                crate::snapshot::RuntimeFault::kernel_failed(Some(loss_msg.clone())),
                loss_msg.clone(),
            );
        });
        self.publish_sysproxy_readback().await;

        if was_tun_active {
            flush_dns_cache_best_effort("watchdog_kernel_loss").await;
        }

        // Bring the kernel back with bounded backoff; the user's system proxy intent is kept and
        // re-applied once the restarted kernel is ready.
        self.schedule_crash_restart(loss_msg);
    }
}
