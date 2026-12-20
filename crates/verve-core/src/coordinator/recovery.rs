//! Automatic kernel crash recovery (bounded exponential restart backoff) and the privileged
//! service maintenance guard.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use verve_kernel::{KernelSupervisor, ProxyKernel};

use crate::coordinator::{AppCoordinator, now_unix_secs, send_reply};
use crate::error::CoreError;
use crate::snapshot::{KernelRecoveryState, ServiceStatus};

/// Sliding window in which unexpected kernel exits are counted.
pub(super) const CRASH_WINDOW: Duration = Duration::from_secs(60);

/// Automatic restarts allowed within [`CRASH_WINDOW`]; one more crash gives up.
pub(super) const MAX_CRASH_RESTARTS: u32 = 3;

/// Outcome of recording an unexpected kernel exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrashDecision {
    /// Restart after `delay`; `attempt` is one-based.
    Retry { delay: Duration, attempt: u32 },
    /// Too many crashes inside the window: stop restarting.
    GiveUp { crashes: u32 },
}

/// Counts unexpected kernel exits inside [`CRASH_WINDOW`] and derives the restart backoff
/// (`base`, `2 * base`, `4 * base`, then give up).
#[derive(Debug, Default)]
pub(crate) struct CrashTracker {
    crashes: VecDeque<Instant>,
}

impl CrashTracker {
    pub(super) fn record(&mut self, now: Instant, base_delay: Duration) -> CrashDecision {
        while self
            .crashes
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > CRASH_WINDOW)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);
        let count = u32::try_from(self.crashes.len()).unwrap_or(u32::MAX);
        if count > MAX_CRASH_RESTARTS {
            return CrashDecision::GiveUp { crashes: count };
        }
        CrashDecision::Retry {
            delay: base_delay.saturating_mul(1 << (count - 1)),
            attempt: count,
        }
    }

    /// Forgets all crashes (manual start/stop or a configuration change).
    pub(super) fn reset(&mut self) {
        self.crashes.clear();
    }
}

/// In-flight privileged service install/repair/uninstall.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ServiceMaintenance {
    /// Whether the kernel was running when maintenance began and must be brought back afterwards.
    pub(super) resume_kernel: bool,
    /// Whether the kernel should also be started once maintenance succeeds (for example after
    /// repairing/installing an unavailable service that blocked the initial boot start).
    pub(super) start_on_success: bool,
    /// Whether to atomically promote Service Mode and enable TUN once service install/repair succeeds.
    pub(super) enable_tun_on_success: bool,
}

/// A user-initiated kernel start that waits for the first-start geo database download.
pub(crate) enum DeferredStart {
    Start(Option<oneshot::Sender<Result<u32, CoreError>>>),
    Restart(Option<oneshot::Sender<Result<u32, CoreError>>>),
    Bootstrap(Option<oneshot::Sender<Result<(), CoreError>>>),
}

/// Errors that a plain restart cannot fix (configuration, port conflict, or installation/service problems).
pub(super) fn is_permanent_start_error(err: &CoreError) -> bool {
    match err {
        CoreError::Compile(_)
        | CoreError::NoActiveProfile
        | CoreError::KernelBinaryNotFound
        | CoreError::ProfileNotFound(_)
        | CoreError::PortInUse { .. }
        | CoreError::ServiceUnavailable { .. }
        | CoreError::Kernel(verve_kernel::KernelError::ServiceUnavailable) => true,
        CoreError::Kernel(verve_kernel::KernelError::ServiceIpc { kind, .. }) => matches!(
            kind,
            verve_kernel::ServiceErrorKind::Unreachable
                | verve_kernel::ServiceErrorKind::Unauthorized
                | verve_kernel::ServiceErrorKind::UnsupportedVersion
                | verve_kernel::ServiceErrorKind::UntrustedBinary
        ),
        _ => false,
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Records an unexpected kernel loss and schedules a bounded automatic restart, or gives up
    /// after more than [`MAX_CRASH_RESTARTS`] crashes inside [`CRASH_WINDOW`].
    ///
    /// The user's persisted system proxy intent is untouched: the OS proxy was restored when
    /// the kernel was lost and is re-applied once the restarted kernel is ready.
    pub(super) fn schedule_crash_restart(&mut self, reason: String) {
        if self.syncable.active_profile_id.is_none() {
            return;
        }
        let decision = self
            .crash_tracker
            .record(Instant::now(), self.config.crash_restart_base_delay);
        match decision {
            CrashDecision::Retry { delay, attempt } => {
                tracing::warn!(
                    attempt,
                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    reason = %reason,
                    "scheduling automatic kernel restart after unexpected exit"
                );
                self.crash_restart_due = Some(tokio::time::Instant::now() + delay);
                let retry_at = now_unix_secs()
                    .saturating_add(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX));
                self.snapshots.publish_runtime(|runtime| {
                    runtime.kernel_recovery = KernelRecoveryState::Restarting {
                        attempt,
                        max_attempts: MAX_CRASH_RESTARTS,
                        retry_at_unix_secs: retry_at,
                        reason: reason.clone(),
                    };
                    runtime.set_fault(
                        crate::snapshot::RuntimeFault::kernel_failed(Some(reason.clone())),
                        reason,
                    );
                });
            }
            CrashDecision::GiveUp { crashes } => {
                tracing::error!(
                    crashes,
                    reason = %reason,
                    "kernel crashed too often; giving up automatic restarts"
                );
                self.crash_restart_due = None;
                let message = format!(
                    "{reason} (automatic restart stopped after {crashes} crashes within {}s)",
                    CRASH_WINDOW.as_secs()
                );
                self.snapshots.publish_runtime(|runtime| {
                    runtime.kernel_recovery = KernelRecoveryState::GaveUp { crashes, reason };
                    runtime.set_fault(
                        crate::snapshot::RuntimeFault {
                            code: crate::snapshot::RuntimeFaultCode::KernelRecoveryGaveUp {
                                crashes,
                            },
                            detail: Some(message.clone()),
                            primary_action: Some(crate::snapshot::RecoveryAction::RestartKernel),
                            secondary_action: Some(
                                crate::snapshot::RecoveryAction::OpenKernelSettings,
                            ),
                        },
                        message,
                    );
                });
            }
        }
    }

    /// Attempts the scheduled automatic restart; a failed attempt counts as another crash.
    pub(super) async fn run_scheduled_crash_restart(&mut self) {
        self.crash_restart_due = None;
        if self.service_maintenance.is_some() {
            // The service is being replaced; resume once maintenance completes instead.
            if let Some(maintenance) = self.service_maintenance.as_mut() {
                maintenance.resume_kernel = true;
            }
            return;
        }
        if self.kernel_expected_running {
            // Someone (the user or an adoption path) already brought the kernel back.
            self.publish_recovery_idle();
            return;
        }

        tracing::info!("attempting automatic kernel restart after unexpected exit");
        match self.handle_start_kernel().await {
            Ok(pid) => {
                tracing::info!(pid, "kernel restarted automatically after unexpected exit");
                self.publish_recovery_idle();
            }
            Err(err) => {
                let reason = format!("automatic kernel restart failed: {err}");
                if is_permanent_start_error(&err) {
                    tracing::error!(error = %err, "automatic kernel restart failed permanently");
                    self.crash_restart_due = None;
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.kernel_recovery = KernelRecoveryState::GaveUp {
                            crashes: 0,
                            reason: reason.clone(),
                        };
                        runtime.set_core_error(&err);
                    });
                } else {
                    self.schedule_crash_restart(reason);
                }
            }
        }
    }

    /// Cancels any pending automatic restart and forgets recorded crashes (manual start/stop).
    pub(super) fn reset_crash_recovery(&mut self) {
        self.crash_tracker.reset();
        self.crash_restart_due = None;
        self.publish_recovery_idle();
    }

    fn publish_recovery_idle(&self) {
        if self.snapshots.snapshot().runtime.kernel_recovery != KernelRecoveryState::Idle {
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_recovery = KernelRecoveryState::Idle;
            });
        }
    }

    /// Marks the start of a privileged service install/repair/uninstall so a service-side
    /// kernel drop is not treated as a crash.
    pub(super) fn begin_service_maintenance(
        &mut self,
        resume_kernel: bool,
        start_on_success: bool,
        enable_tun_on_success: bool,
    ) {
        self.cancel_boot_service_retry(true);
        tracing::info!(
            resume_kernel,
            start_on_success,
            enable_tun_on_success,
            "privileged service maintenance started"
        );
        let prev = self.service_maintenance;
        let resume_kernel =
            resume_kernel || prev.is_some_and(|maintenance| maintenance.resume_kernel);
        let start_on_success =
            start_on_success || prev.is_some_and(|maintenance| maintenance.start_on_success);
        let enable_tun_on_success = enable_tun_on_success
            || prev.is_some_and(|maintenance| maintenance.enable_tun_on_success);
        self.service_maintenance = Some(ServiceMaintenance {
            resume_kernel,
            start_on_success,
            enable_tun_on_success,
        });
    }

    /// Ends privileged service maintenance and brings the kernel back if it was running before,
    /// starts it when `start_on_success` was armed and the service is now healthy, or atomically
    /// promotes Service Mode and enables TUN when `enable_tun_on_success` was armed.
    pub(super) async fn finish_service_maintenance(
        &mut self,
        service_healthy: bool,
    ) -> Result<(), CoreError> {
        let Some(maintenance) = self.service_maintenance.take() else {
            return Ok(());
        };
        self.watchdog_consecutive_ipc_failures = 0;

        if maintenance.enable_tun_on_success
            && service_healthy
            && let Err(err) = self.handle_set_tun_enabled(true).await
        {
            tracing::warn!(
                error = %err,
                "enabling TUN after privileged service install/repair failed"
            );
            self.snapshots.publish_runtime(|r| r.set_core_error(&err));
            return Err(err);
        }

        let should_start = maintenance.resume_kernel
            || (service_healthy
                && (maintenance.start_on_success
                    || (maintenance.enable_tun_on_success
                        && self.syncable.active_profile_id.is_some())));
        tracing::info!(
            resume_kernel = maintenance.resume_kernel,
            start_on_success = maintenance.start_on_success,
            enable_tun_on_success = maintenance.enable_tun_on_success,
            service_healthy,
            should_start,
            "privileged service maintenance finished"
        );
        if !should_start {
            return Ok(());
        }

        let _ = self.supervisor.refresh_running().await;
        if self.kernel_expected_running
            && self.supervisor.is_running()
            && self.kernel.fetch_version().await.is_ok()
        {
            // The kernel survived maintenance (or was already started by `handle_set_tun_enabled`).
            return Ok(());
        }

        // The kernel went down with the old service process: publish it as stopped (without a
        // crash or system proxy teardown) and start it again on the current supervisor.
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.tun_enabled = false;
            if is_service && matches!(runtime.service_status, ServiceStatus::Available { .. }) {
                runtime.service_status = ServiceStatus::Available { running_pid: None };
            }
        });

        match self.handle_start_kernel().await {
            Ok(pid) => {
                tracing::info!(pid, "kernel restarted after privileged service maintenance");
                Ok(())
            }
            Err(err) => {
                tracing::warn!(error = %err, "kernel restart after service maintenance failed");
                // Now the kernel is really gone: never leave the OS proxy on a dead port.
                self.disable_os_sysproxy_best_effort("service_maintenance_restart_failed")
                    .await;
                self.clear_proxies_slice();
                self.publish_sysproxy_readback().await;
                let reason = format!("kernel restart after service maintenance failed: {err}");
                if is_permanent_start_error(&err) {
                    self.snapshots
                        .publish_runtime(|runtime| runtime.set_core_error(&err));
                } else {
                    self.schedule_crash_restart(reason);
                }
                if maintenance.enable_tun_on_success {
                    Err(err)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Runs a (possibly deferred) user-initiated start command and replies to its caller.
    pub(super) async fn run_start_action(&mut self, action: DeferredStart) {
        match action {
            DeferredStart::Start(reply) => {
                let res = self.handle_start_kernel().await;
                self.publish_start_error(&res);
                send_reply("start_kernel", reply, res);
            }
            DeferredStart::Restart(reply) => {
                let res = self.handle_restart_kernel().await;
                self.publish_start_error(&res);
                send_reply("restart_kernel", reply, res);
            }
            DeferredStart::Bootstrap(reply) => {
                let res = self.handle_bootstrap_runtime().await;
                self.publish_start_error(&res);
                send_reply("bootstrap_runtime", reply, res);
            }
        }
    }

    fn publish_start_error<T>(&self, res: &Result<T, CoreError>) {
        if let Err(err) = res {
            tracing::warn!(error = %err, "kernel start/restart failed");
            self.snapshots.publish_runtime(|r| r.set_core_error(err));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_tracker_backs_off_and_gives_up_within_window() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let base = s(1);
        let mut tracker = CrashTracker::default();
        assert_eq!(
            tracker.record(t0, base),
            CrashDecision::Retry {
                delay: s(1),
                attempt: 1
            }
        );
        assert_eq!(
            tracker.record(t0 + s(5), base),
            CrashDecision::Retry {
                delay: s(2),
                attempt: 2
            }
        );
        assert_eq!(
            tracker.record(t0 + s(10), base),
            CrashDecision::Retry {
                delay: s(4),
                attempt: 3
            }
        );
        assert_eq!(
            tracker.record(t0 + s(20), base),
            CrashDecision::GiveUp { crashes: 4 }
        );

        let mut tracker = CrashTracker::default();
        tracker.record(t0, base);
        tracker.record(t0 + s(30), base);
        tracker.record(t0 + s(50), base);
        // The first crash left the 60 s window.
        assert_eq!(
            tracker.record(t0 + s(61), base),
            CrashDecision::Retry {
                delay: s(4),
                attempt: 3
            }
        );
        tracker.reset();
        assert_eq!(
            tracker.record(t0 + s(62), base),
            CrashDecision::Retry {
                delay: s(1),
                attempt: 1
            }
        );
    }

    #[test]
    fn permanent_start_errors_are_not_retried() {
        assert!(is_permanent_start_error(&CoreError::KernelBinaryNotFound));
        assert!(is_permanent_start_error(&CoreError::NoActiveProfile));
        assert!(is_permanent_start_error(&CoreError::PortInUse {
            port: 7897,
            detail: "in use".into(),
        }));
        assert!(is_permanent_start_error(&CoreError::Kernel(
            verve_kernel::KernelError::ServiceIpc {
                kind: verve_kernel::ServiceErrorKind::Unauthorized,
                message: "denied".into(),
            }
        )));
        assert!(!is_permanent_start_error(&CoreError::Kernel(
            verve_kernel::KernelError::Timeout
        )));
    }
}
