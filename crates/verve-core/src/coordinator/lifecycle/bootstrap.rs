//! Cold-boot service readiness and the coordinator-driven retry schedule.

use std::time::Duration;

use verve_kernel::{KernelError, KernelSupervisor, ProxyKernel};
use verve_sys::WindowsServiceScmState;

use crate::coordinator::AppCoordinator;
use crate::coordinator::recovery::is_permanent_start_error;
use crate::error::CoreError;
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::{KernelTransitionState, ServiceStatus};

/// Backoff delays between non-blocking cold-boot `verve-service` pipe readiness retries
/// (`500ms, 1s, 2s, 2s, 3s, 3s, 4s`), capped overall by [`BOOT_SERVICE_RETRY_MAX_WINDOW`].
const BOOT_SERVICE_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(3),
    Duration::from_secs(4),
];

/// Hard total window for cold-boot `verve-service` pipe readiness retries (25 s).
const BOOT_SERVICE_RETRY_MAX_WINDOW: Duration = Duration::from_secs(25);

/// Maximum system uptime (`GetTickCount64`) during which an `AutoStart` service still in SCM
/// `Stopped` state is treated as a cold-boot startup race rather than a dead service.
const COLD_BOOT_UPTIME_THRESHOLD: Duration = Duration::from_secs(120);

/// Tracks an active non-blocking cold-boot `verve-service` pipe readiness retry schedule.
#[derive(Debug)]
pub(crate) struct BootServiceRetryState {
    deadline: tokio::time::Instant,
    next_attempt: tokio::time::Instant,
    attempt_index: usize,
}

impl BootServiceRetryState {
    fn schedule(
        previous: Option<&Self>,
        now: tokio::time::Instant,
        delays: &[Duration],
        max_window: Duration,
    ) -> Option<Self> {
        let (index, deadline) = match previous {
            Some(state) => (state.attempt_index, state.deadline),
            None => (0, now + max_window),
        };
        if now >= deadline {
            return None;
        }
        let delay = *delays.get(index)?;
        Some(Self {
            deadline,
            next_attempt: now + delay.min(deadline - now),
            attempt_index: index + 1,
        })
    }
}

/// Returns `true` when an unprivileged Windows SCM observation indicates `verve-service` is still
/// starting during cold boot and warrants bounded non-blocking pipe retries.
const fn should_retry_boot_service(
    scm_state: WindowsServiceScmState,
    system_uptime: Duration,
) -> bool {
    match scm_state {
        WindowsServiceScmState::StartPending => true,
        WindowsServiceScmState::Stopped { auto_start: true } => {
            system_uptime.as_secs() < COLD_BOOT_UPTIME_THRESHOLD.as_secs()
        }
        WindowsServiceScmState::NotInstalled
        | WindowsServiceScmState::Disabled
        | WindowsServiceScmState::Stopped { auto_start: false }
        | WindowsServiceScmState::Running => false,
    }
}

pub(super) fn is_service_pipe_not_ready_kernel_error(err: &KernelError) -> bool {
    match err {
        KernelError::Io(io_err) => {
            io_err.kind() == std::io::ErrorKind::NotFound
                || io_err.kind() == std::io::ErrorKind::ConnectionRefused
                || io_err.raw_os_error() == Some(2)
        }
        KernelError::ServiceIpc {
            kind: verve_kernel::ServiceErrorKind::Unreachable,
            ..
        }
        | KernelError::ServiceUnavailable => true,
        _ => false,
    }
}

pub(super) fn is_service_pipe_not_ready_error(err: &CoreError) -> bool {
    match err {
        CoreError::Kernel(k_err) => is_service_pipe_not_ready_kernel_error(k_err),
        CoreError::ServiceUnavailable {
            kind: ServiceErrorKind::Unreachable,
            ..
        } => true,
        _ => false,
    }
}

async fn probe_boot_service_scm(
    probe_override: Option<crate::coordinator::BootServiceScmProbe>,
) -> Option<(WindowsServiceScmState, Duration)> {
    if let Some(probe) = probe_override {
        return tokio::task::spawn_blocking(move || probe())
            .await
            .ok()
            .flatten();
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(|| {
            verve_sys::query_windows_service_state(verve_protocol::WINDOWS_SERVICE_NAME)
                .ok()
                .map(|state| (state, verve_sys::windows_system_uptime()))
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Returns the next scheduled cold-boot `verve-service` retry instant, if armed.
    pub(in crate::coordinator) fn boot_service_retry_next_attempt(
        &self,
    ) -> Option<tokio::time::Instant> {
        self.boot_service_retry.as_ref().map(|s| s.next_attempt)
    }

    /// Cancels any active cold-boot `verve-service` retry schedule.
    pub(in crate::coordinator) fn cancel_boot_service_retry(
        &mut self,
        reset_transition_if_starting: bool,
    ) {
        if self.boot_service_retry.take().is_some()
            && reset_transition_if_starting
            && self.snapshots.snapshot().runtime.kernel_transition
                == KernelTransitionState::Starting
        {
            self.set_kernel_transition(KernelTransitionState::Idle);
        }
    }

    async fn schedule_boot_service_retry(
        &mut self,
        previous: Option<&BootServiceRetryState>,
        err: &CoreError,
    ) -> bool {
        let Some((scm_state, uptime)) =
            probe_boot_service_scm(self.config.boot_service_scm_probe.clone()).await
        else {
            return false;
        };
        if !should_retry_boot_service(scm_state, uptime) {
            tracing::debug!(
                ?scm_state,
                uptime_secs = uptime.as_secs(),
                "skipping cold-boot service pipe retry based on SCM state"
            );
            return false;
        }

        let now = tokio::time::Instant::now();
        let Some(schedule) = BootServiceRetryState::schedule(
            previous,
            now,
            self.config
                .boot_service_retry_delays_override
                .as_deref()
                .unwrap_or(BOOT_SERVICE_RETRY_BACKOFFS),
            self.config
                .boot_service_retry_max_window_override
                .unwrap_or(BOOT_SERVICE_RETRY_MAX_WINDOW),
        ) else {
            return false;
        };
        tracing::info!(
            ?scm_state,
            uptime_secs = uptime.as_secs(),
            attempt = schedule.attempt_index,
            delay_ms = u64::try_from((schedule.next_attempt - now).as_millis()).unwrap_or(u64::MAX),
            error = %err,
            "scheduling non-blocking cold-boot service pipe retry"
        );
        self.boot_service_retry = Some(schedule);
        self.set_kernel_transition(KernelTransitionState::Starting);
        true
    }

    fn publish_boot_service_unavailable(&self, detail: &str) -> CoreError {
        let err = CoreError::ServiceUnavailable {
            kind: ServiceErrorKind::Unreachable,
            detail: detail.to_owned(),
        };
        self.snapshots.publish_runtime(|runtime| {
            runtime.service_status = ServiceStatus::Unavailable {
                reason: Some(detail.to_owned()),
            };
            runtime.service_error_kind = Some(ServiceErrorKind::Unreachable);
            runtime.service_needs_repair = false;
        });
        err
    }

    /// Advances an armed non-blocking cold-boot `verve-service` retry attempt on `run_loop`.
    pub(in crate::coordinator) async fn poll_boot_service_retry(&mut self) {
        let Some(state) = self.boot_service_retry.take() else {
            return;
        };
        if !self.local.service_mode_enabled
            || !matches!(self.supervisor, KernelSupervisor::Service(_))
            || self.supervisor.is_running()
            || self.service_maintenance.is_some()
            || self.syncable.active_profile_id.is_none()
        {
            if self.snapshots.snapshot().runtime.kernel_transition
                == KernelTransitionState::Starting
            {
                self.set_kernel_transition(KernelTransitionState::Idle);
            }
            self.mark_initial_bootstrap_settled("boot_service_retry_superseded");
            return;
        }

        match self.bootstrap_runtime_inner().await {
            Ok(()) => {
                tracing::info!(
                    attempts = state.attempt_index + 1,
                    "verve-service became ready during cold-boot retry; kernel started"
                );
                self.pending_network_boot_retry = false;
                self.set_kernel_transition(KernelTransitionState::Idle);
                self.spawn_service_probe();
                self.mark_initial_bootstrap_settled("boot_service_retry_succeeded");
            }
            Err(err) => {
                let pipe_pending = is_service_pipe_not_ready_error(&err);
                if pipe_pending && self.schedule_boot_service_retry(Some(&state), &err).await {
                    return;
                }
                self.set_kernel_transition(KernelTransitionState::Idle);
                let final_err = if pipe_pending {
                    let detail = format!(
                        "verve-service pipe did not become ready after {} cold-boot attempt(s): {}",
                        state.attempt_index + 1,
                        err
                    );
                    self.publish_boot_service_unavailable(&detail)
                } else {
                    err
                };
                tracing::warn!(
                    error = %final_err,
                    "cold-boot verve-service retry stopped without starting kernel"
                );
                self.snapshots
                    .publish_runtime(|r| r.set_core_error(&final_err));
                self.spawn_service_probe();
                self.mark_initial_bootstrap_settled("boot_service_retry_exhausted");
            }
        }
    }

    /// Async boot/runtime bootstrap: adopts any already-running service-supervised kernel, starts
    /// the kernel if an active profile is configured, applies desired OS system proxy intent once
    /// ready, and probes `verve-service` metadata afterwards so stale pre-start probes never
    /// overwrite the live running PID or re-inject a cleared `last_exit_reason`.
    ///
    /// When Service Mode encounters a `NotFound` pipe error during Windows cold boot while SCM
    /// reports the service is still starting, arms a non-blocking `boot_service_retry` schedule
    /// instead of immediately publishing a red fault.
    pub(in crate::coordinator) async fn handle_bootstrap_runtime(
        &mut self,
    ) -> Result<(), CoreError> {
        self.cancel_boot_service_retry(false);
        match self.bootstrap_runtime_inner().await {
            Ok(()) => {
                self.pending_network_boot_retry = false;
                self.set_kernel_transition(KernelTransitionState::Idle);
                self.spawn_service_probe();
                self.mark_initial_bootstrap_settled("bootstrap_succeeded");
                Ok(())
            }
            Err(err) => {
                if matches!(self.supervisor, KernelSupervisor::Service(_))
                    && is_service_pipe_not_ready_error(&err)
                {
                    if self.schedule_boot_service_retry(None, &err).await {
                        return Ok(());
                    }
                    self.set_kernel_transition(KernelTransitionState::Idle);
                    let detail = err.to_string();
                    let final_err = self.publish_boot_service_unavailable(&detail);
                    self.spawn_service_probe();
                    self.mark_initial_bootstrap_settled("bootstrap_service_unavailable");
                    return Err(final_err);
                }

                self.set_kernel_transition(KernelTransitionState::Idle);
                self.spawn_service_probe();
                if self.config.launched_at_login && !is_permanent_start_error(&err) {
                    self.pending_network_boot_retry = true;
                }
                self.mark_initial_bootstrap_settled("bootstrap_failed");
                Err(err)
            }
        }
    }

    async fn bootstrap_runtime_inner(&mut self) -> Result<(), CoreError> {
        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            match self.supervisor.refresh_running().await {
                Ok(_) => {
                    if self.reconcile_existing_running_kernel().await?.is_some() {
                        return Ok(());
                    }
                }
                Err(err)
                    if self.syncable.active_profile_id.is_some()
                        && is_service_pipe_not_ready_kernel_error(&err) =>
                {
                    return Err(CoreError::Kernel(err));
                }
                Err(_) => {}
            }
        }

        if self.syncable.active_profile_id.is_some() && !self.supervisor.is_running() {
            self.start_kernel(super::StartMode::Bootstrap).await?;
        } else if self.supervisor.is_running()
            && self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
        {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    #[test]
    fn retries_observe_one_deadline_and_stop_after_the_last_delay() {
        let now = Instant::now();
        let second = Duration::from_secs(1);
        let delays = [second, second * 3];
        let first = BootServiceRetryState::schedule(None, now, &delays, second * 2).unwrap();
        assert_eq!(first.next_attempt, now + second);
        let last =
            BootServiceRetryState::schedule(Some(&first), first.next_attempt, &delays, second * 2)
                .unwrap();
        assert_eq!(last.next_attempt, first.deadline);
        assert_eq!(last.deadline, now + second * 2);
        assert!(
            BootServiceRetryState::schedule(Some(&first), first.deadline, &delays, second)
                .is_none()
        );
        assert!(
            BootServiceRetryState::schedule(Some(&last), first.next_attempt, &delays, second)
                .is_none()
        );
        assert!(BootServiceRetryState::schedule(None, now, &[], second).is_none());
        assert!(BootServiceRetryState::schedule(None, now, &delays, Duration::ZERO).is_none());
    }

    #[test]
    fn stopped_automatic_service_can_retry_only_before_the_cold_boot_cutoff() {
        let automatic = WindowsServiceScmState::Stopped { auto_start: true };
        assert!(should_retry_boot_service(
            automatic,
            COLD_BOOT_UPTIME_THRESHOLD - Duration::from_secs(1)
        ));
        assert!(!should_retry_boot_service(
            automatic,
            COLD_BOOT_UPTIME_THRESHOLD
        ));
        assert!(!should_retry_boot_service(
            WindowsServiceScmState::Stopped { auto_start: false },
            Duration::ZERO
        ));
    }
}
