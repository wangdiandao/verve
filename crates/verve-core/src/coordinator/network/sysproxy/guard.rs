//! Reconcile live proxy and TUN state and pause the guard on repeated external changes.

use std::time::{Duration, Instant};

use verve_kernel::ProxyKernel;
use verve_sys::SystemProxyBackend;

use super::os_proxy_routes_to_local_port;
use crate::coordinator::AppCoordinator;

/// Interval between OS system proxy / live TUN read-backs while the kernel runs (independent of
/// the System Proxy Guard re-apply interval). Reading WinINET / `GET /configs` is cheap.
const RUNTIME_STATE_READBACK_INTERVAL: Duration = Duration::from_secs(5);

/// Window in which the System Proxy Guard counts external changes of the OS proxy.
const SYSPROXY_TAMPER_WINDOW: Duration = Duration::from_secs(60);

/// External OS proxy changes tolerated inside [`SYSPROXY_TAMPER_WINDOW`]; one more pauses the
/// guard instead of fighting another application forever.
const SYSPROXY_TAMPER_LIMIT: usize = 5;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Periodic runtime-state reconciliation run from the coordinator watchdog tick.
    ///
    /// While the kernel runs, the OS system proxy and Mihomo's live TUN state are read back every
    /// [`RUNTIME_STATE_READBACK_INTERVAL`] and published to `RuntimeSlice` regardless of whether
    /// the System Proxy Guard is enabled; the guard only controls whether drift is re-applied
    /// (on its own configurable interval).
    pub(in crate::coordinator) async fn reconcile_runtime_state_if_due(&mut self) {
        if self.host_suspended() || !self.kernel_expected_running || !self.supervisor.is_running() {
            return;
        }

        let guard_interval = self
            .config
            .sysproxy_guard_interval_override
            .unwrap_or_else(|| Duration::from_secs(self.syncable.sysproxy_guard_interval_secs));
        let readback_interval = self
            .config
            .sysproxy_guard_interval_override
            .unwrap_or(RUNTIME_STATE_READBACK_INTERVAL);
        let guard_due = self.syncable.sysproxy_guard_enabled
            && self.sysproxy_applied
            && self.last_sysproxy_guard_check.elapsed() >= guard_interval;
        let readback_due = self.last_runtime_readback.elapsed() >= readback_interval;
        if !guard_due && !readback_due {
            return;
        }

        self.reconcile_sysproxy_state(guard_due, true).await;
        if readback_due {
            self.verify_live_tun_state_readback().await;
        }
    }

    /// Optionally re-applies Verve's takeover on drift (`reapply`, System Proxy Guard), then reads
    /// back the live OS proxy and publishes whether it actually routes through Verve.
    ///
    /// When `count_tamper` is `false` (for example after an OS wake or network-change event),
    /// re-applying drift does not increment the tamper circuit-breaker counter.
    ///
    /// If the OS proxy was changed externally while the guard is disabled, Verve relinquishes
    /// ownership (drops its takeover marker) so stopping the kernel never overwrites the
    /// user's or another application's newer proxy settings.
    pub(in crate::coordinator::network) async fn reconcile_sysproxy_state(
        &mut self,
        reapply: bool,
        count_tamper: bool,
    ) {
        self.last_runtime_readback = Instant::now();
        if reapply {
            self.verify_sysproxy_guard_now(count_tamper).await;
        }

        let Some(live) = self.read_os_sysproxy_routes_to_verve().await else {
            return;
        };

        if self.sysproxy_applied && !live && !self.syncable.sysproxy_guard_enabled {
            tracing::warn!(
                "OS system proxy was changed externally while System Proxy Guard is disabled; relinquishing Verve takeover"
            );
            if let Err(err) = self.disable_os_sysproxy().await {
                tracing::warn!(error=%err,"failed to relinquish system proxy takeover");
            }
        }

        self.publish_sysproxy_truth(live);
    }

    /// Reports the active local endpoint or owned external PAC, without executing the script.
    pub(in crate::coordinator) async fn read_os_sysproxy_routes_to_verve(
        &mut self,
    ) -> Option<bool> {
        let manager = self.sysproxy_manager.clone();
        let port = self.syncable.mixed_port;
        match tokio::task::spawn_blocking(move || manager.backend().get_detailed()).await {
            Ok(Ok(state)) => Some(match &self.local.system_proxy_pac_url {
                Some(url) => self.sysproxy_applied && state.matches_pac(url.as_str()),
                None => os_proxy_routes_to_local_port(&state, port),
            }),
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "failed to read back OS system proxy state");
                None
            }
            Err(err) => {
                tracing::debug!(error = %err, "OS system proxy read-back task failed");
                None
            }
        }
    }

    /// Publishes `RuntimeSlice::system_proxy_enabled = live` only when it changed.
    pub(in crate::coordinator) fn publish_sysproxy_truth(&self, live: bool) {
        if self.snapshots.snapshot().runtime.system_proxy_enabled != live {
            self.snapshots.publish_runtime(|runtime| {
                runtime.system_proxy_enabled = live;
            });
        }
    }

    /// Reads back and publishes the OS proxy state after a takeover/restore attempt (used on both
    /// success and failure paths so the switch never shows stale intent).
    pub(in crate::coordinator) async fn publish_sysproxy_readback(&mut self) {
        if let Some(live) = self.read_os_sysproxy_routes_to_verve().await {
            self.publish_sysproxy_truth(live);
        } else {
            self.publish_sysproxy_truth(self.sysproxy_applied);
        }
    }

    /// Immediately verifies that host OS system proxy (including bypass list, PAC, and AutoDetect)
    /// still matches Verve's takeover target and re-applies on drift inside `spawn_blocking`.
    ///
    /// When another application changes the OS proxy more than [`SYSPROXY_TAMPER_LIMIT`] times
    /// within [`SYSPROXY_TAMPER_WINDOW`], the guard pauses (publishing
    /// `RuntimeSlice::sysproxy_guard_paused`) instead of fighting it; toggling System Proxy or
    /// the guard setting resumes it.
    async fn verify_sysproxy_guard_now(&mut self, count_tamper: bool) {
        self.last_sysproxy_guard_check = Instant::now();
        if !self.sysproxy_applied
            || !self.syncable.system_proxy_enabled
            || self.sysproxy_guard_paused
        {
            return;
        }

        let manager = self.sysproxy_manager.clone();
        let port = self.syncable.mixed_port;
        let bypass = self.effective_bypass_list();
        let drift_reason = {
            let manager = manager.clone();
            let pac = self.local.system_proxy_pac_url.clone();
            tokio::task::spawn_blocking(move || match pac {
                Some(url) => Ok(manager
                    .backend()
                    .get_detailed()?
                    .pac_drift_reason(url.as_str())),
                None => manager.check_drift_reason("127.0.0.1", port, &bypass),
            })
            .await
        };
        let reason = match drift_reason {
            Ok(Ok(Some(reason))) => reason,
            Ok(Ok(None)) => return,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "system proxy guard failed to read OS proxy");
                return;
            }
            Err(err) => {
                tracing::warn!(error = %err, "system proxy guard blocking task failed");
                return;
            }
        };

        if count_tamper && self.record_sysproxy_tamper(Instant::now()) {
            tracing::warn!(
                limit = SYSPROXY_TAMPER_LIMIT,
                window_secs = SYSPROXY_TAMPER_WINDOW.as_secs(),
                drift_reason = %reason,
                "OS system proxy keeps being changed by another application; pausing System Proxy Guard"
            );
            self.snapshots.publish_runtime(|runtime| {
                runtime.sysproxy_guard_paused = true;
            });
            return;
        }

        match self
            .apply_proxy_target(self.local.system_proxy_pac_url.clone())
            .await
        {
            Ok(()) => {
                tracing::warn!(
                    desired_port = port,
                    drift_reason = %reason,
                    "system proxy drift detected by guard; re-applied Verve takeover"
                );
            }
            Err(err) => {
                tracing::warn!(error = %err, "system proxy guard failed to re-apply OS proxy");
            }
        }
    }

    /// Records one external OS proxy change seen by the guard; returns `true` (and pauses the
    /// guard) once more than [`SYSPROXY_TAMPER_LIMIT`] changes fall inside the window.
    fn record_sysproxy_tamper(&mut self, now: Instant) -> bool {
        while self
            .sysproxy_guard_tampers
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= SYSPROXY_TAMPER_WINDOW)
        {
            self.sysproxy_guard_tampers.pop_front();
        }
        self.sysproxy_guard_tampers.push_back(now);
        if self.sysproxy_guard_tampers.len() > SYSPROXY_TAMPER_LIMIT {
            self.sysproxy_guard_paused = true;
        }
        self.sysproxy_guard_paused
    }

    /// Clears guard contention state after an explicit user decision (System Proxy toggle or
    /// guard policy change) so the guard resumes re-applying.
    pub(super) fn resume_sysproxy_guard(&mut self) {
        self.sysproxy_guard_tampers.clear();
        if self.sysproxy_guard_paused {
            self.sysproxy_guard_paused = false;
            tracing::info!("System Proxy Guard resumed by user action");
            self.snapshots.publish_runtime(|runtime| {
                runtime.sysproxy_guard_paused = false;
            });
        }
    }
}
