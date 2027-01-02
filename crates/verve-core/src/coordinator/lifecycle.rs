//! Kernel transitions and shared cleanup for a stopped or lost kernel.

mod bootstrap;
mod reload;
mod shutdown;
mod startup;
mod supervision;
mod system_proxy;
mod tun;
mod watchdog;

pub(super) use bootstrap::BootServiceRetryState;
pub(super) use supervision::resolve_kernel_binary_resolution_for;
pub(super) use system_proxy::flush_dns_cache_best_effort;
pub(super) use tun::TunStartVerifyState;

use verve_kernel::{KernelSupervisor, ProxyKernel};

use self::bootstrap::is_service_pipe_not_ready_error;
use crate::coordinator::AppCoordinator;
use crate::error::CoreError;
use crate::snapshot::{KernelTransitionState, RuntimeSlice, ServiceStatus};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartMode {
    Explicit,
    Bootstrap,
}

/// Drop process-specific state without changing the current OS proxy readback.
pub(super) fn clear_kernel_identity(runtime: &mut RuntimeSlice) {
    runtime.kernel_running = false;
    runtime.kernel_pid = None;
    runtime.kernel_version = None;
    runtime.kernel_started_at_unix_secs = None;
    runtime.tun_enabled = false;
    runtime.running_previous_revision = None;
}

fn clear_stopped_runtime(runtime: &mut RuntimeSlice) {
    clear_kernel_identity(runtime);
    runtime.system_proxy_enabled = false;
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Neither the replacement kernel nor the previous one could be started.
    pub(super) async fn stop_after_failed_rollback(&mut self, reason: &'static str) {
        self.disable_os_sysproxy_best_effort(reason).await;
        self.clear_proxies_slice();
        self.snapshots.publish_runtime(clear_stopped_runtime);
    }

    /// Publishes an updated [`KernelTransitionState`] only when it differs from the snapshot.
    fn set_kernel_transition(&self, next: KernelTransitionState) {
        if self.snapshots.snapshot().runtime.kernel_transition != next {
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_transition = next;
            });
        }
    }

    pub(super) async fn handle_start_kernel(&mut self) -> Result<u32, CoreError> {
        self.cancel_boot_service_retry(false);
        self.pending_network_boot_retry = false;
        self.start_kernel(StartMode::Explicit).await
    }

    async fn start_kernel(&mut self, mode: StartMode) -> Result<u32, CoreError> {
        let owns_transition =
            self.snapshots.snapshot().runtime.kernel_transition == KernelTransitionState::Idle;
        if owns_transition {
            self.set_kernel_transition(KernelTransitionState::Starting);
        }
        let res = self.adopt_or_start_kernel(mode).await;
        let keep_starting_for_boot_retry = mode == StartMode::Bootstrap
            && res.as_ref().is_err_and(is_service_pipe_not_ready_error);
        if owns_transition && !keep_starting_for_boot_retry {
            self.set_kernel_transition(KernelTransitionState::Idle);
        }
        res
    }

    pub(super) async fn handle_stop_kernel(&mut self) -> Result<(), CoreError> {
        self.cancel_boot_service_retry(true);
        self.pending_network_boot_retry = false;
        self.mark_initial_bootstrap_settled("stop_kernel");
        let owns_transition =
            self.snapshots.snapshot().runtime.kernel_transition == KernelTransitionState::Idle;
        if owns_transition {
            self.set_kernel_transition(KernelTransitionState::Stopping);
        }
        let res = self.handle_stop_kernel_inner().await;
        if owns_transition {
            self.set_kernel_transition(KernelTransitionState::Idle);
        }
        res
    }

    async fn handle_stop_kernel_inner(&mut self) -> Result<(), CoreError> {
        self.bump_service_probe_epoch();
        let was_tun_active = self.snapshots.snapshot().runtime.tun_enabled;
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        self.stop_kernel_monitoring();

        // ALWAYS disable/restore OS System Proxy before stopping Mihomo so browsers/OS traffic
        // are never blackholed against a dead local port (preserving desired `syncable` intent).
        self.disable_os_sysproxy_best_effort("stop_kernel").await;

        let _ = self.supervisor.refresh_running().await;
        let stop_res = self.stop_supervisor().await;
        self.remove_stale_unix_socket();

        self.snapshots.publish_runtime(|runtime| {
            clear_stopped_runtime(runtime);
            runtime.clear_all_faults();
            if is_service && matches!(runtime.service_status, ServiceStatus::Available { .. }) {
                runtime.service_status = ServiceStatus::Available { running_pid: None };
            }
            if stop_res.is_ok() {
                runtime.set_service_last_exit_reason(None);
            }
        });
        self.clear_proxies_slice();
        self.clear_live_telemetry_rates();
        // If restoring the OS proxy failed it may still point at the dead port; show the truth so
        // the user can switch it off.
        self.publish_sysproxy_readback().await;

        if was_tun_active {
            flush_dns_cache_best_effort("stop_kernel").await;
        }
        self.mark_exit_ip_stale();

        stop_res
    }

    pub(super) async fn handle_restart_kernel(&mut self) -> Result<u32, CoreError> {
        self.cancel_boot_service_retry(false);
        self.pending_network_boot_retry = false;
        self.set_kernel_transition(KernelTransitionState::Restarting);
        let res = async {
            let _ = self.supervisor.refresh_running().await;
            if self.supervisor.is_running() {
                self.handle_stop_kernel().await?;
            }
            self.handle_start_kernel().await
        }
        .await;
        self.set_kernel_transition(KernelTransitionState::Idle);
        res
    }

    /// Resets transient live throughput/memory readouts when the kernel stops so Overview does
    /// not freeze on stale non-zero speeds, while preserving cumulative totals and chart history.
    fn clear_live_telemetry_rates(&self) {
        let snap = self.snapshots.snapshot();
        let current = &snap.telemetry;
        if current.download_bps == 0 && current.upload_bps == 0 && current.memory_bytes == 0 {
            return;
        }
        self.snapshots.publish_telemetry(|telemetry| {
            telemetry.download_bps = 0;
            telemetry.upload_bps = 0;
            telemetry.memory_bytes = 0;
        });
    }

    fn stop_kernel_monitoring(&mut self) {
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.watchdog_consecutive_ipc_failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TunUnavailableReason;

    #[test]
    fn failed_start_and_confirmed_stop_have_distinct_proxy_semantics() {
        let mut runtime = RuntimeSlice {
            kernel_running: true,
            kernel_pid: Some(42),
            kernel_version: Some("test".into()),
            kernel_started_at_unix_secs: Some(12),
            tun_enabled: true,
            system_proxy_enabled: true,
            running_previous_revision: Some("old".into()),
            ..RuntimeSlice::default()
        };
        clear_kernel_identity(&mut runtime);
        assert!(!runtime.kernel_running);
        assert_eq!(runtime.kernel_pid, None);
        assert_eq!(runtime.kernel_version, None);
        assert_eq!(runtime.kernel_started_at_unix_secs, None);
        assert!(!runtime.tun_enabled);
        assert_eq!(runtime.running_previous_revision, None);
        assert!(runtime.system_proxy_enabled);
        clear_stopped_runtime(&mut runtime);
        assert!(!runtime.system_proxy_enabled);
    }

    #[test]
    fn orthogonal_fault_slots_do_not_clobber_each_other() {
        let mut runtime = crate::snapshot::RuntimeSlice::default();
        let tun_err = TunUnavailableReason::DeviceCreationFailed;
        runtime.set_tun_fault(
            crate::snapshot::RuntimeFault::from_tun_unavailable(tun_err),
            tun_err.to_string(),
        );
        runtime.set_sysproxy_fault(
            crate::snapshot::RuntimeFault::from_core_error(&CoreError::Sys(
                verve_sys::SysError::Proxy("registry locked".into()),
            )),
            "system proxy error: registry locked".into(),
        );

        // Clearing sysproxy fault preserves TUN fault and promotes it to primary.
        runtime.clear_sysproxy_fault();
        assert!(runtime.sysproxy_fault.is_none());
        assert_eq!(
            runtime.last_error.as_deref(),
            Some(tun_err.to_string().as_str())
        );

        // Clearing kernel fault also preserves TUN fault.
        runtime.clear_kernel_fault();
        assert!(runtime.tun_fault.is_some());
        assert_eq!(
            runtime.last_error.as_deref(),
            Some(tun_err.to_string().as_str())
        );

        // Clearing TUN fault clears everything.
        runtime.clear_tun_fault();
        assert!(runtime.last_error.is_none());
        assert!(runtime.last_fault.is_none());
    }
}
