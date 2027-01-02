//! Verify live TUN state on startup, reload, explicit toggles and periodic readbacks.

use std::time::Duration;

use verve_kernel::{KernelSupervisor, ProxyKernel};

use crate::coordinator::AppCoordinator;
use crate::error::TunUnavailableReason;

/// Maximum time to wait for Mihomo to report its TUN device up after a fresh kernel start, clean
/// restart, or in-place TUN `PATCH /configs` (non-blocking startup grace window).
///
/// Mihomo serves its controller concurrently with applying the initial config, and on a Windows
/// cold boot the OS PnP subsystem can take 10+ seconds to start the Wintun adapter while other
/// boot drivers and services initialize.
const TUN_START_VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum time to wait inline when the user explicitly toggles TUN ON and Mihomo creates the
/// device asynchronously (via `PATCH /configs` or Direct -> Service promotion).
const TUN_TOGGLE_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// Poll interval while waiting for the TUN device to come up.
const TUN_START_VERIFY_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Per-request timeout for live TUN state probes (`GET /configs`).
const TUN_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Tracks an active non-blocking TUN startup/reload verification grace window.
#[derive(Debug, Clone, Copy)]
pub(in crate::coordinator) struct TunStartVerifyState {
    deadline: tokio::time::Instant,
    next_poll: tokio::time::Instant,
    /// Whether at least one probe during this grace window explicitly saw `tun.enable == false`.
    confirmed_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TunProbeOutcome {
    Up,
    Down,
    ProbeFailed,
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Publishes an updated `tun_verifying` flag only when it differs from the snapshot.
    fn set_tun_verifying(&self, verifying: bool) {
        if self.snapshots.snapshot().runtime.tun_verifying != verifying {
            self.snapshots.publish_runtime(|runtime| {
                runtime.tun_verifying = verifying;
            });
        }
    }

    fn tun_start_verify_timeout(&self) -> Duration {
        self.config
            .tun_start_verify_timeout_override
            .unwrap_or(TUN_START_VERIFY_TIMEOUT)
    }

    fn tun_toggle_verify_timeout(&self) -> Duration {
        self.config
            .tun_start_verify_timeout_override
            .unwrap_or(TUN_TOGGLE_VERIFY_TIMEOUT)
    }

    fn tun_verify_poll_interval(timeout: Duration) -> Duration {
        TUN_START_VERIFY_POLL_INTERVAL.min((timeout / 4).max(Duration::from_millis(10)))
    }

    /// Cancels any active non-blocking TUN startup/reload verification grace window.
    pub(in crate::coordinator) fn clear_tun_start_verification(&mut self) {
        self.tun_start_verify = None;
        self.set_tun_verifying(false);
    }

    /// Returns the next scheduled poll instant when a TUN startup grace window is active.
    pub(in crate::coordinator) fn tun_start_verify_next_poll(
        &self,
    ) -> Option<tokio::time::Instant> {
        self.tun_start_verify.map(|state| state.next_poll)
    }

    fn tun_requested_while_running(&self) -> bool {
        self.syncable.tun_enabled && self.kernel_expected_running && self.supervisor.is_running()
    }

    async fn probe_tun_active_once(&mut self) -> TunProbeOutcome {
        match tokio::time::timeout(TUN_PROBE_TIMEOUT, self.kernel.fetch_tun_active()).await {
            Ok(Ok(Some(true) | None)) => TunProbeOutcome::Up,
            Ok(Ok(Some(false))) => TunProbeOutcome::Down,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "live TUN state probe failed");
                TunProbeOutcome::ProbeFailed
            }
            Err(_) => {
                tracing::debug!("live TUN state probe timed out");
                TunProbeOutcome::ProbeFailed
            }
        }
    }

    fn report_tun_unavailable(&self) -> TunUnavailableReason {
        let reason = self.tun_unavailable_reason();
        let message = reason.to_string();
        tracing::warn!(reason = ?reason, detail = %message, "kernel reports the TUN device is not up");
        self.publish_tun_truth(false, Some(reason));
        reason
    }

    /// Starts (or immediately completes) non-blocking TUN verification after a fresh kernel start,
    /// clean restart, or in-place TUN `PATCH /configs`.
    ///
    /// Probes once immediately so already-ready devices publish `tun_enabled = true` with zero
    /// latency; if the device is not up yet (for example Wintun PnP initialization during a
    /// Windows cold boot), arms a non-blocking grace window polled by `run_loop` so neither
    /// system proxy takeover nor coordinator commands stall and premature `DeviceCreationFailed`
    /// alerts are suppressed until the grace window expires.
    pub(in crate::coordinator) async fn begin_tun_start_verification(&mut self) {
        if !self.tun_requested_while_running() {
            self.clear_tun_start_verification();
            self.publish_tun_truth(false, None);
            return;
        }

        match self.probe_tun_active_once().await {
            TunProbeOutcome::Up => {
                self.clear_tun_start_verification();
                self.publish_tun_truth(true, None);
            }
            outcome @ (TunProbeOutcome::Down | TunProbeOutcome::ProbeFailed) => {
                let confirmed_down = matches!(outcome, TunProbeOutcome::Down);
                let timeout = self.tun_start_verify_timeout();
                if timeout.is_zero() {
                    self.clear_tun_start_verification();
                    if confirmed_down {
                        self.report_tun_unavailable();
                    } else {
                        tracing::warn!(
                            "live TUN probe failed during startup verification; keeping tun_enabled = false until confirmed"
                        );
                        self.publish_tun_truth(false, None);
                    }
                    return;
                }

                self.publish_tun_truth(false, None);
                let now = tokio::time::Instant::now();
                let deadline = now + timeout;
                let poll = Self::tun_verify_poll_interval(timeout);
                let next_poll = (now + poll).min(deadline);
                self.tun_start_verify = Some(TunStartVerifyState {
                    deadline,
                    next_poll,
                    confirmed_down,
                });
                self.set_tun_verifying(true);
                tracing::debug!(
                    timeout_ms = timeout.as_millis(),
                    confirmed_down,
                    "TUN device not yet reported up after kernel start/reload; entering async grace window"
                );
            }
        }
    }

    /// Advances an active non-blocking TUN startup verification grace window on its poll tick or
    /// when triggered early by a periodic read-back / OS network transition event.
    pub(in crate::coordinator) async fn poll_tun_start_verify(&mut self) {
        let Some(mut state) = self.tun_start_verify else {
            return;
        };
        if !self.tun_requested_while_running() {
            self.clear_tun_start_verification();
            self.publish_tun_truth(false, None);
            return;
        }

        match self.probe_tun_active_once().await {
            TunProbeOutcome::Up => {
                self.clear_tun_start_verification();
                self.publish_tun_truth(true, None);
                return;
            }
            TunProbeOutcome::Down => {
                state.confirmed_down = true;
            }
            TunProbeOutcome::ProbeFailed => {}
        }

        let now = tokio::time::Instant::now();
        if now < state.deadline {
            let poll = Self::tun_verify_poll_interval(self.tun_start_verify_timeout());
            state.next_poll = (now + poll).min(state.deadline);
            self.tun_start_verify = Some(state);
            return;
        }

        self.clear_tun_start_verification();
        if state.confirmed_down {
            self.report_tun_unavailable();
        } else {
            tracing::warn!(
                "TUN startup verification grace window expired without a successful probe; keeping tun_enabled = false"
            );
            self.publish_tun_truth(false, None);
        }
    }

    /// Confirms live TUN state on periodic read-back, OS wake/network events, or synchronous
    /// `PUT /configs` reloads.
    ///
    /// While a startup/reload grace window is active, advances that grace window instead of
    /// emitting premature `DeviceCreationFailed` warnings (and clears it immediately as soon as
    /// Mihomo reports the TUN device up).
    pub(in crate::coordinator) async fn verify_live_tun_state_readback(&mut self) {
        if self.tun_start_verify.is_some() {
            self.poll_tun_start_verify().await;
            return;
        }

        if !self.tun_requested_while_running() {
            self.publish_tun_truth(false, None);
            return;
        }

        match self.probe_tun_active_once().await {
            TunProbeOutcome::Up => self.publish_tun_truth(true, None),
            TunProbeOutcome::Down => {
                self.report_tun_unavailable();
            }
            TunProbeOutcome::ProbeFailed => {}
        }
    }

    /// Synchronously confirms that TUN came up for an explicit user `SetTunEnabled(true)` command.
    ///
    /// If the preceding start/reload armed an async grace window (for example a `PATCH /configs`
    /// or Direct -> Service restart where Mihomo creates Wintun concurrently), waits inline up to
    /// [`TUN_TOGGLE_VERIFY_TIMEOUT`] (consuming the grace window) before deciding success or
    /// returning [`TunUnavailableReason`]. For synchronous `PUT /configs` reloads with no pending
    /// grace window, probes once immediately with zero wait.
    pub(in crate::coordinator) async fn confirm_tun_enabled_blocking(
        &mut self,
    ) -> Option<TunUnavailableReason> {
        let pending = self.tun_start_verify.take();
        if !self.tun_requested_while_running() {
            self.set_tun_verifying(false);
            self.publish_tun_truth(false, None);
            return None;
        }

        let wait_for_device = pending.is_some();
        if wait_for_device {
            self.set_tun_verifying(true);
        }
        let timeout = if wait_for_device {
            self.tun_toggle_verify_timeout()
        } else {
            Duration::ZERO
        };
        let poll = Self::tun_verify_poll_interval(timeout);
        let deadline = tokio::time::Instant::now() + timeout;
        let mut confirmed_down = pending.is_some_and(|state| state.confirmed_down);

        loop {
            match self.probe_tun_active_once().await {
                TunProbeOutcome::Up => {
                    self.set_tun_verifying(false);
                    self.publish_tun_truth(true, None);
                    return None;
                }
                TunProbeOutcome::Down => confirmed_down = true,
                TunProbeOutcome::ProbeFailed => {}
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            tokio::time::sleep(poll.min(deadline - now)).await;
        }

        self.set_tun_verifying(false);
        if !confirmed_down {
            if wait_for_device {
                tracing::warn!(
                    "TUN toggle verification could not confirm device state because probes failed; keeping tun_enabled = false"
                );
                self.publish_tun_truth(false, None);
            }
            return None;
        }

        Some(self.report_tun_unavailable())
    }

    /// Publishes `tun_enabled = live` only when something changed, attaching `error` into the
    /// orthogonal `tun_fault` slot (or clearing `tun_fault` once the device is confirmed up).
    fn publish_tun_truth(&self, live: bool, error: Option<TunUnavailableReason>) {
        let snapshot = self.snapshots.snapshot();
        let runtime = &snapshot.runtime;
        let clear_stale_tun_error = live && runtime.tun_fault.is_some();
        let next_fault = error.map(crate::snapshot::RuntimeFault::from_tun_unavailable);
        let error_changed = next_fault.is_some() && runtime.tun_fault != next_fault;
        if runtime.tun_enabled == live && !clear_stale_tun_error && !error_changed {
            return;
        }
        self.snapshots.publish_runtime(|runtime| {
            runtime.tun_enabled = live;
            if clear_stale_tun_error {
                runtime.clear_tun_fault();
            }
            if let Some(reason) = error {
                runtime.set_tun_fault(
                    crate::snapshot::RuntimeFault::from_tun_unavailable(reason),
                    reason.to_string(),
                );
            }
        });
    }

    /// Classifies why Mihomo failed to create the TUN device.
    fn tun_unavailable_reason(&self) -> TunUnavailableReason {
        let privileged = matches!(self.supervisor, KernelSupervisor::Service(_))
            || verve_sys::is_process_elevated();
        if privileged {
            TunUnavailableReason::DeviceCreationFailed
        } else {
            TunUnavailableReason::InsufficientPrivileges
        }
    }
}
