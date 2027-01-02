//! Normal shutdown and time-bounded Windows session cleanup.

use std::time::Duration;

use verve_kernel::ProxyKernel;

use super::{clear_stopped_runtime, flush_dns_cache_best_effort};
use crate::coordinator::{AppCoordinator, usage::Recorder};
use crate::error::CoreError;

/// Hard total deadline for OS session-ending (logoff/shutdown) cleanup so Windows never kills the
/// process before OS System Proxy is restored.
const SESSION_ENDING_HARD_DEADLINE: Duration = Duration::from_secs(2);

impl<K: ProxyKernel> AppCoordinator<K> {
    fn begin_shutdown(&mut self) -> bool {
        if self.shutdown_completed {
            self.notify_session_end_complete();
            return false;
        }
        self.shutdown_completed = true;
        true
    }

    fn notify_session_end_complete(&self) {
        if let Some(ref bus) = self.os_events {
            bus.notify_session_end_complete();
        }
    }

    fn publish_shutdown(&mut self) {
        self.remove_stale_unix_socket();
        self.clear_proxies_slice();
        self.snapshots.publish_runtime(clear_stopped_runtime);
    }

    pub(in crate::coordinator) async fn handle_shutdown(&mut self) -> Result<(), CoreError> {
        if !self.begin_shutdown() {
            return Ok(());
        }

        let was_tun_active = self.snapshots.snapshot().runtime.tun_enabled;
        self.shutdown_token.cancel();
        self.cancel_boot_service_retry(true);
        self.pending_network_boot_retry = false;
        self.mark_initial_bootstrap_settled("shutdown");
        self.stop_kernel_monitoring();
        self.crash_restart_due = None;
        if let Some(ref mgr) = self.hotkey_manager {
            mgr.shutdown();
        }
        self.stop_usage().await;
        self.telemetry.shutdown().await;

        // Cleanly restore/disable OS system proxy WITHOUT overwriting `syncable.system_proxy_enabled`
        // on disk so the user's "keep proxy enabled across reboots" intent is preserved.
        self.disable_os_sysproxy_best_effort("shutdown").await;

        let stop_res = self.stop_supervisor().await;
        self.publish_shutdown();

        if was_tun_active {
            flush_dns_cache_best_effort("shutdown").await;
        }
        self.notify_session_end_complete();
        stop_res
    }

    /// Urgent OS session-ending cleanup (Windows `WM_QUERYENDSESSION` / `WM_ENDSESSION`):
    /// disables OS System Proxy immediately and stops the kernel within a hard 2-second deadline.
    pub(in crate::coordinator) async fn handle_session_ending(&mut self) -> Result<(), CoreError> {
        if !self.begin_shutdown() {
            return Ok(());
        }

        let deadline = tokio::time::Instant::now() + SESSION_ENDING_HARD_DEADLINE;
        self.shutdown_token.cancel();
        self.cancel_boot_service_retry(true);
        self.pending_network_boot_retry = false;
        self.mark_initial_bootstrap_settled("session_ending");
        let usage_flush = self.usage.take().map(Recorder::begin_stop);
        self.stop_kernel_monitoring();
        if let Some(ref mgr) = self.hotkey_manager {
            mgr.shutdown();
        }

        // Priority 1: restore OS System Proxy immediately so next login never hits a dead proxy.
        let remaining_for_proxy = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !remaining_for_proxy.is_zero() {
            let _ = tokio::time::timeout(
                remaining_for_proxy,
                self.disable_os_sysproxy_best_effort("session_ending"),
            )
            .await;
        }

        // Priority 2: stop kernel within remaining deadline budget.
        let remaining_for_stop = deadline.saturating_duration_since(tokio::time::Instant::now());
        let stop_res = if remaining_for_stop.is_zero() {
            tracing::warn!("session-ending deadline reached before kernel stop completed");
            Ok(())
        } else {
            match tokio::time::timeout(remaining_for_stop, self.stop_supervisor()).await {
                Ok(res) => res,
                Err(_) => {
                    tracing::warn!("session-ending kernel stop timed out at 2s hard deadline");
                    Ok(())
                }
            }
        };

        self.publish_shutdown();
        if let Some(flush) = usage_flush
            && !matches!(
                tokio::time::timeout_at(deadline, flush).await,
                Ok(Ok(Ok(())))
            )
        {
            tracing::warn!("session ended before final usage write completed");
        }
        self.notify_session_end_complete();
        stop_res
    }
}
