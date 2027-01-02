//! Wake and network-change recovery with bounded health checks.

use std::time::{Duration, Instant};

use verve_kernel::ProxyKernel;
use verve_sys::collect_network_interfaces;

use crate::coordinator::AppCoordinator;
use crate::coordinator::lifecycle::flush_dns_cache_best_effort;

/// Timeout for probing Mihomo health after OS wake or network change.
const WAKE_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Minimum cooldown between bounded wake/network-change TUN self-heal attempts.
const TUN_WAKE_RECOVERY_COOLDOWN: Duration = Duration::from_secs(60);

/// Minimum cooldown between consecutive `network_changed` recoveries so rapid OS bursts cannot
/// repeatedly tear down live connections. Never suppresses `wake_up`.
const NETWORK_CHANGE_RECOVERY_COOLDOWN: Duration = Duration::from_secs(5);

/// Short delay before retrying a failed post-wake `fetch_version()` probe prior to escalating to
/// kernel recovery.
const WAKE_HEALTH_RETRY_DELAY: Duration = Duration::from_millis(250);

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Responds to debounced `OsEvent::WakeUp` or `OsEvent::NetworkChanged` by verifying kernel
    /// liveness & control-plane health (escalating unresponsive kernels to recovery), closing stale
    /// connections, flushing Mihomo's regular DNS cache (preserving Fake-IP mappings so live apps
    /// holding cached `198.18.x.x` addresses do not break), flushing OS DNS cache on wake,
    /// recycling telemetry WS streams, re-verifying System Proxy Guard without incrementing tamper
    /// counts, attempting bounded TUN self-heal when TUN died across sleep, refreshing proxies,
    /// clearing offline profile refresh backoffs, and asynchronously refreshing host netinfo.
    pub(in crate::coordinator) async fn handle_os_wake_or_network_change(
        &mut self,
        reason: &'static str,
    ) {
        if reason == "network_changed" {
            if self
                .last_network_change_recovery
                .is_some_and(|at| at.elapsed() < NETWORK_CHANGE_RECOVERY_COOLDOWN)
            {
                tracing::debug!(
                    cooldown_secs = NETWORK_CHANGE_RECOVERY_COOLDOWN.as_secs(),
                    "skipping duplicate network_changed recovery inside cooldown window"
                );
                return;
            }
            self.last_network_change_recovery = Some(Instant::now());
        }
        tracing::info!(reason, "handling OS power/network transition event");
        self.check_kernel_liveness().await;
        if self.kernel_expected_running && self.supervisor.is_running() {
            let mut health_err: Option<String> = None;
            for attempt in 0..2 {
                if attempt > 0 {
                    tokio::time::sleep(WAKE_HEALTH_RETRY_DELAY).await;
                }
                match tokio::time::timeout(WAKE_HEALTH_PROBE_TIMEOUT, self.kernel.fetch_version())
                    .await
                {
                    Ok(Ok(version)) => {
                        tracing::debug!(
                            reason,
                            ?version,
                            "Mihomo control plane healthy after OS transition"
                        );
                        health_err = None;
                        break;
                    }
                    Ok(Err(err)) => {
                        health_err = Some(err.to_string());
                    }
                    Err(_) => {
                        health_err = Some("control-plane probe timed out".into());
                    }
                }
            }

            if let Some(detail) = health_err {
                let loss_msg =
                    format!("Mihomo control plane unresponsive after {reason}: {detail}");
                tracing::error!(reason, detail = %detail, "escalating post-transition control-plane failure to kernel recovery");
                let _ = self.stop_supervisor().await;
                self.handle_confirmed_kernel_loss(loss_msg, None).await;
                self.on_network_recovered_profile_updates();
                return;
            }

            // Close stale half-open sockets and flush Mihomo's regular DNS cache across sleep or
            // genuine primary outbound network switches so subsequent requests do not hang on stale
            // routes. Preserve Mihomo's Fake-IP pool (`flush_fakeip_cache` remains manual-only) so
            // applications caching `198.18.x.x` addresses continue mapping cleanly, and restrict
            // OS-wide resolver flushes to system wake (TUN toggle and kernel stop flush explicitly).
            if let Err(err) = self.kernel.close_connection(None).await {
                tracing::debug!(reason, error = %err, "failed to close stale connections after OS transition");
            }
            if let Err(err) = self.kernel.flush_dns_cache().await {
                tracing::debug!(reason, error = %err, "failed to flush kernel DNS cache after OS transition");
            }
            if reason == "wake_up" {
                flush_dns_cache_best_effort(reason).await;
            }

            // Recycle leased telemetry WebSockets so half-open pipes reconnect immediately.
            self.telemetry.reconnect_all();

            // Read back (and, with the guard enabled, re-apply) the OS proxy WITHOUT counting this
            // OS transition against the external-tamper circuit breaker.
            self.reconcile_sysproxy_state(
                self.sysproxy_applied && self.syncable.sysproxy_guard_enabled,
                false,
            )
            .await;
            self.verify_live_tun_state_readback().await;

            // If TUN is desired and is confirmed down (outside an active startup grace window),
            // attempt bounded self-healing once per cooldown window.
            if self.syncable.tun_enabled
                && self.tun_start_verify.is_none()
                && !self.snapshots.snapshot().runtime.tun_enabled
            {
                let cooldown_ok = self
                    .last_tun_wake_recovery
                    .is_none_or(|at| at.elapsed() >= TUN_WAKE_RECOVERY_COOLDOWN);
                if cooldown_ok {
                    self.last_tun_wake_recovery = Some(Instant::now());
                    tracing::warn!(
                        reason,
                        "TUN device down after OS transition; attempting bounded TUN recovery"
                    );
                    let patch = serde_json::json!({ "tun": { "enable": true } });
                    let patched = self.kernel.patch_config(&patch).await.is_ok();
                    if patched {
                        self.begin_tun_start_verification().await;
                    } else if let Some(active_id) = self.syncable.active_profile_id.clone()
                        && let Err(err) = self
                            .compile_reload_and_refresh_active(&active_id, None)
                            .await
                    {
                        tracing::warn!(
                            reason,
                            error = %err,
                            "bounded TUN recovery reload after OS transition failed"
                        );
                    }
                }
            }

            if let Err(err) = self.refresh_proxies_internal().await {
                tracing::debug!(
                    reason,
                    error = %err,
                    "proxy refresh after OS transition failed"
                );
            }
        } else if reason == "network_changed"
            && self.pending_network_boot_retry
            && !self.kernel_expected_running
            && !self.supervisor.is_running()
            && self.boot_service_retry.is_none()
            && self.service_maintenance.is_none()
            && self.syncable.active_profile_id.is_some()
        {
            self.pending_network_boot_retry = false;
            tracing::info!(
                "network became available after offline cold-boot failure; retrying bootstrap once"
            );
            self.start_with_geo_gate(crate::coordinator::recovery::DeferredStart::Bootstrap(None))
                .await;
        }

        // Clear offline subscription-refresh backoff and promptly re-check any due profiles.
        self.on_network_recovered_profile_updates();

        tokio::task::spawn_blocking(move || {
            let interfaces = collect_network_interfaces();
            tracing::debug!(
                reason,
                interface_count = interfaces.len(),
                "refreshed host network interfaces after OS transition"
            );
        });
    }
}
