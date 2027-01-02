//! Routing mode (`PATCH /configs`), system proxy takeover + guard, OS wake/network recovery,
//! transactional network/TUN/DNS/kernel/external-controller settings, and service control.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use verve_compiler::{CompileDiagnostic, CompilerPipeline};
use verve_config::{
    DnsConfig, ExternalControllerConfig, KV_META_SERVICE_RECEIPT_KEY, MAX_KV_META_VALUE_BYTES,
    SyncableConfig, TunConfig,
};
use verve_kernel::{
    DnsQueryResult, KernelError, KernelSupervisor, ProxyKernel, ProxyMode, ServiceIpcClient,
};
use verve_sync::sha256_hex;
use verve_sys::{
    SystemProxyBackend, SystemProxyState, collect_network_interfaces, is_process_elevated,
    resolve_sysproxy_bypass,
};

use crate::commands::{KernelCommand, ServiceControlAction};
use crate::coordinator::lifecycle::flush_dns_cache_best_effort;
use crate::coordinator::ports::{
    precheck_external_controller_available, precheck_mixed_port_available,
    precheck_mixed_port_ipv6_only,
};
use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{
    AppCoordinator, InternalEvent, ServiceProbeResult, now_unix_secs, proxy_mode_to_str, send_reply,
};
use crate::error::{CoreError, TunUnavailableReason};
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::{ServiceBusyAction, ServiceDriftReason, ServiceStatus};

/// Advisory installation receipt persisted in `state.db` `kv_meta` under `"service:receipt"`.
///
/// Strictly a UI/diagnostic hint used by `verve-core` to classify same-path binary digest changes
/// (`ServiceDriftReason::KernelDigestChanged`) before kernel start. `verve-service` never reads or
/// trusts this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServiceReceipt {
    pub(crate) service_version: String,
    #[serde(default)]
    pub(crate) kernel_path: Option<String>,
    #[serde(default)]
    pub(crate) kernel_sha256: Option<String>,
    #[serde(default)]
    pub(crate) trusted_dirs: Vec<String>,
}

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

/// Interval between OS system proxy / live TUN read-backs while the kernel runs (independent of
/// the System Proxy Guard re-apply interval). Reading WinINET / `GET /configs` is cheap.
const RUNTIME_STATE_READBACK_INTERVAL: Duration = Duration::from_secs(5);

/// Maximum duration to poll `verve-service` IPC readiness after elevated installation.
const SERVICE_INSTALL_READY_POLL_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for a freshly installed `verve-service` to accept IPC handshakes.
const SERVICE_INSTALL_READY_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Window in which the System Proxy Guard counts external changes of the OS proxy.
const SYSPROXY_TAMPER_WINDOW: Duration = Duration::from_secs(60);

/// External OS proxy changes tolerated inside [`SYSPROXY_TAMPER_WINDOW`]; one more pauses the
/// guard instead of fighting another application forever.
const SYSPROXY_TAMPER_LIMIT: usize = 5;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_kernel_command(&mut self, command: KernelCommand) {
        match command {
            KernelCommand::BootstrapRuntime { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Bootstrap(reply))
                    .await;
            }
            KernelCommand::StartKernel { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Start(reply)).await;
            }
            KernelCommand::StopKernel { reply } => {
                self.reset_crash_recovery();
                self.cancel_deferred_starts();
                let res = self.handle_stop_kernel().await;
                send_reply("stop_kernel", reply, res);
            }
            KernelCommand::RestartKernel { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Restart(reply))
                    .await;
            }
            KernelCommand::SetProxyMode { mode, reply } => {
                let res = self.handle_set_proxy_mode(mode).await;
                send_reply("set_proxy_mode", reply, res);
            }
            KernelCommand::SetSystemProxy { enabled, reply } => {
                let res = self.handle_set_system_proxy(enabled).await;
                if let Err(ref err) = res {
                    self.snapshots.publish_runtime(|r| r.set_core_error(err));
                }
                send_reply("set_system_proxy", reply, res);
            }
            #[cfg(windows)]
            KernelCommand::UwpDiagnostics { change, reply } => {
                let manager = self.sysproxy_manager.clone();
                let snapshot = self.snapshots.snapshot();
                let runtime = &snapshot.runtime;
                let (port, running, tun) = (
                    runtime.mixed_port,
                    runtime.kernel_running,
                    runtime.tun_enabled,
                );
                tokio::task::spawn_blocking(move || {
                    if !reply.is_closed() {
                        let report = crate::uwp::diagnose(
                            || manager.backend().get_detailed(),
                            port,
                            running,
                            tun,
                            change,
                        );
                        let _ = reply.send(report);
                    }
                });
            }
            KernelCommand::SetSystemProxyPac { url, reply } => {
                let res = self.handle_system_proxy_pac(url).await;
                send_reply("set_system_proxy_pac", reply, res);
            }
            KernelCommand::UpdateSysproxyPolicy {
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
                reply,
            } => {
                let res = self
                    .handle_update_sysproxy_policy(
                        use_default_bypass,
                        sysproxy_guard_enabled,
                        sysproxy_guard_interval_secs,
                        auto_disable_sysproxy_on_tun,
                    )
                    .await;
                send_reply("update_sysproxy_policy", reply, res);
            }
            KernelCommand::SetTunEnabled { enabled, reply } => {
                let res = self.handle_set_tun_enabled(enabled).await;
                if let Err(ref err) = res
                    && !matches!(err, CoreError::TunUnavailable(_))
                {
                    self.snapshots.publish_runtime(|r| r.set_core_error(err));
                }
                send_reply("set_tun_enabled", reply, res);
            }
            KernelCommand::UpdateNetworkSettings {
                mixed_port,
                allow_lan,
                ipv6,
                system_proxy_bypass,
                reply,
            } => {
                let res = self
                    .handle_update_network_settings(
                        mixed_port,
                        allow_lan,
                        ipv6,
                        system_proxy_bypass,
                    )
                    .await;
                send_reply("update_network_settings", reply, res);
            }
            KernelCommand::UpdateTunSettings {
                tun,
                tun_interface_name,
                reply,
            } => {
                let res = self
                    .handle_update_tun_settings(tun, tun_interface_name)
                    .await;
                send_reply("update_tun_settings", reply, res);
            }
            KernelCommand::UpdateKernelSettings {
                log_level,
                unified_delay,
                auto_close_connections,
                default_delay_test_url,
                default_delay_test_timeout_ms,
                reply,
            } => {
                let res = self
                    .handle_update_kernel_settings(
                        log_level,
                        unified_delay,
                        auto_close_connections,
                        default_delay_test_url,
                        default_delay_test_timeout_ms,
                    )
                    .await;
                send_reply("update_kernel_settings", reply, res);
            }
            KernelCommand::SetTcpConcurrent { enabled, reply } => {
                let res = self.handle_set_tcp_concurrent(enabled).await;
                send_reply("set_tcp_concurrent", reply, res);
            }
            KernelCommand::SetSnifferMode { mode, reply } => {
                let res = self.handle_set_sniffer_mode(mode).await;
                send_reply("set_sniffer_mode", reply, res);
            }
            KernelCommand::SetFindProcessMode { mode, reply } => {
                let res = self.handle_set_find_process_mode(mode).await;
                send_reply("set_find_process_mode", reply, res);
            }
            KernelCommand::SetMihomoBinaryPath { binary_path, reply } => {
                let res = self.handle_set_mihomo_binary_path(binary_path);
                send_reply("set_mihomo_binary_path", reply, res);
            }
            KernelCommand::UpdateDnsSettings { dns, reply } => {
                let res = self.handle_update_dns_settings(dns).await;
                send_reply("update_dns_settings", reply, res);
            }
            KernelCommand::UpdateGeoData { reply } => {
                self.spawn_unified_geo_update(false, reply);
            }
            KernelCommand::SetGeoAutoUpdateIntervalDays { days, reply } => {
                let res = self.handle_set_geo_auto_update_interval_days(days);
                send_reply("set_geo_auto_update_interval_days", reply, res);
            }
            KernelCommand::QueryDns {
                name,
                record_type,
                reply,
            } => {
                self.handle_query_dns(name, record_type, reply);
            }
            KernelCommand::FlushFakeIpCache { reply } => {
                self.handle_flush_fakeip_cache(reply);
            }
            KernelCommand::FlushDnsCache { reply } => {
                self.handle_flush_dns_cache(reply);
            }
            KernelCommand::UpdateExternalControllerSettings { config, reply } => {
                let res = self
                    .handle_update_external_controller_settings(config)
                    .await;
                send_reply("update_external_controller_settings", reply, res);
            }
        }
    }

    pub(super) fn effective_bypass_list(&self) -> Vec<String> {
        resolve_sysproxy_bypass(
            &self.syncable.system_proxy_bypass,
            self.syncable.use_default_bypass,
        )
        .entries
    }

    /// Publishes the custom bypass entries the host OS proxy cannot express (and therefore
    /// ignores) so the UI can warn instead of letting them disappear silently.
    fn publish_bypass_diagnostics(&self) {
        let dropped = dropped_custom_bypass(&self.syncable);
        if !dropped.is_empty() {
            tracing::warn!(
                ?dropped,
                "system proxy bypass entries are not supported by the OS proxy and are ignored"
            );
        }
        if self.snapshots.snapshot().runtime.sysproxy_bypass_dropped != dropped {
            self.snapshots.publish_runtime(|runtime| {
                runtime.sysproxy_bypass_dropped = dropped;
            });
        }
    }

    /// Periodic runtime-state reconciliation run from the coordinator watchdog tick.
    ///
    /// While the kernel runs, the OS system proxy and Mihomo's live TUN state are read back every
    /// [`RUNTIME_STATE_READBACK_INTERVAL`] and published to `RuntimeSlice` regardless of whether
    /// the System Proxy Guard is enabled; the guard only controls whether drift is re-applied
    /// (on its own configurable interval).
    pub(super) async fn reconcile_runtime_state_if_due(&mut self) {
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
    pub(super) async fn reconcile_sysproxy_state(&mut self, reapply: bool, count_tamper: bool) {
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
    pub(super) async fn read_os_sysproxy_routes_to_verve(&mut self) -> Option<bool> {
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
    pub(super) fn publish_sysproxy_truth(&self, live: bool) {
        if self.snapshots.snapshot().runtime.system_proxy_enabled != live {
            self.snapshots.publish_runtime(|runtime| {
                runtime.system_proxy_enabled = live;
            });
        }
    }

    /// Reads back and publishes the OS proxy state after a takeover/restore attempt (used on both
    /// success and failure paths so the switch never shows stale intent).
    pub(super) async fn publish_sysproxy_readback(&mut self) {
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
    pub(super) async fn verify_sysproxy_guard_now(&mut self, count_tamper: bool) {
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
    fn resume_sysproxy_guard(&mut self) {
        self.sysproxy_guard_tampers.clear();
        if self.sysproxy_guard_paused {
            self.sysproxy_guard_paused = false;
            tracing::info!("System Proxy Guard resumed by user action");
            self.snapshots.publish_runtime(|runtime| {
                runtime.sysproxy_guard_paused = false;
            });
        }
    }

    /// Fails every start that was waiting for the geo database download (the user stopped the
    /// kernel in the meantime).
    fn cancel_deferred_starts(&mut self) {
        for action in std::mem::take(&mut self.deferred_starts) {
            let cancelled = || CoreError::InvalidInput("kernel start cancelled by stop".into());
            match action {
                DeferredStart::Start(reply) | DeferredStart::Restart(reply) => {
                    send_reply("start_kernel", reply, Err(cancelled()));
                }
                DeferredStart::Bootstrap(reply) => {
                    send_reply("bootstrap_runtime", reply, Err(cancelled()));
                }
            }
        }
    }

    /// Responds to debounced `OsEvent::WakeUp` or `OsEvent::NetworkChanged` by verifying kernel
    /// liveness & control-plane health (escalating unresponsive kernels to recovery), closing stale
    /// connections, flushing Mihomo's regular DNS cache (preserving Fake-IP mappings so live apps
    /// holding cached `198.18.x.x` addresses do not break), flushing OS DNS cache on wake,
    /// recycling telemetry WS streams, re-verifying System Proxy Guard without incrementing tamper
    /// counts, attempting bounded TUN self-heal when TUN died across sleep, refreshing proxies,
    /// clearing offline profile refresh backoffs, and asynchronously refreshing host netinfo.
    pub(super) async fn handle_os_wake_or_network_change(&mut self, reason: &'static str) {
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

    /// Switches global proxy mode via fast `PATCH /configs` (`<5ms`), persists `settings.toml`,
    /// updates committed `active.yaml` (and re-stages it in Service Mode so rollback never
    /// silently reverts the proxy mode), honors `auto_close_connections`, and refreshes proxies
    /// when switching to `ProxyMode::Global` so `GLOBAL.now` stays up-to-date.
    pub(super) async fn handle_set_proxy_mode(&mut self, mode: ProxyMode) -> Result<(), CoreError> {
        let mode_str = proxy_mode_to_str(mode).to_owned();
        let mode_changed = self.syncable.proxy_mode != mode_str;

        if self.supervisor.is_running() {
            self.kernel.set_mode(mode).await?;
        }

        self.syncable.proxy_mode = mode_str.clone();
        self.config_manager.save_syncable(&self.syncable)?;

        // Keep committed `active.yaml` (and service-staged copy) in sync with the new mode so
        // subsequent restarts or rollbacks never revert to a stale proxy mode.
        let runtime_dir = self.config_manager.runtime_dir();
        let active_path = runtime_dir.join("active.yaml");
        if active_path.is_file()
            && let Ok(existing) = tokio::fs::read_to_string(&active_path).await
        {
            let updated = update_yaml_top_level_mode(&existing, &mode_str);
            if updated != existing {
                let write_path = active_path.clone();
                match tokio::task::spawn_blocking(move || {
                    verve_config::atomic_write_str(&write_path, &updated)
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::debug!(error = %err, "failed to update active.yaml mode");
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "failed to join active.yaml mode update");
                    }
                }
            }
            if matches!(self.supervisor, KernelSupervisor::Service(_))
                && let Err(err) = self
                    .supervisor
                    .stage_runtime(&active_path, &runtime_dir)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed to re-stage service active.yaml after proxy mode change"
                );
            }
        }

        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = mode;
        });
        if mode_changed {
            self.mark_exit_ip_stale();
        }
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if self.supervisor.is_running() {
            if mode_changed && self.syncable.auto_close_connections {
                if let Err(err) = self.kernel.close_connection(None).await {
                    tracing::warn!(
                        error = %err,
                        "auto_close_connections after proxy mode change failed"
                    );
                } else {
                    self.snapshots.publish_activity(|activity| {
                        activity.connections = Arc::new(Vec::new());
                    });
                }
            }
            if mode == ProxyMode::Global
                && let Err(err) = self.refresh_proxies_internal().await
            {
                tracing::debug!(
                    error = %err,
                    "proxy topology refresh after switching to Global mode failed"
                );
            }
        }

        Ok(())
    }

    pub(super) async fn handle_set_system_proxy(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.resume_sysproxy_guard();
        let apply_res = if enabled {
            let _ = self.supervisor.refresh_running().await;
            if !self.supervisor.is_running() {
                return Err(CoreError::Kernel(KernelError::NotRunning));
            }
            self.apply_os_sysproxy_enabled().await
        } else {
            match self.disable_os_sysproxy().await {
                Ok(()) if self.local.system_proxy_pac_url.is_none() => {
                    self.clear_foreign_os_proxy_to_verve().await
                }
                Ok(()) => Ok(()),
                Err(err) => Err(err),
            }
        };

        // Always publish the OS read-back so a failed (or partially applied) change never leaves
        // the switch showing the requested intent.
        self.publish_sysproxy_readback().await;
        apply_res?;

        self.syncable.system_proxy_enabled = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.mark_exit_ip_stale();
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// When disabling, also turns off an OS proxy that still routes through Verve's port without a
    /// Verve takeover marker (for example set manually), so "off" is really off.
    async fn clear_foreign_os_proxy_to_verve(&mut self) -> Result<(), CoreError> {
        let manager = self.sysproxy_manager.clone();
        let port = self.syncable.mixed_port;
        tokio::task::spawn_blocking(move || {
            let backend = manager.backend();
            let state = backend.get_detailed()?;
            if os_proxy_routes_to_local_port(&state, port) {
                tracing::info!("turning off OS system proxy that still routes through Verve");
                backend.apply_detailed(&SystemProxyState {
                    enable: false,
                    ..state
                })?;
            }
            Ok::<(), verve_sys::SysError>(())
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        Ok(())
    }

    async fn handle_system_proxy_pac(
        &mut self,
        url: Option<verve_config::PacUrl>,
    ) -> Result<(), CoreError> {
        if self.local.system_proxy_pac_url == url {
            return Ok(());
        }
        let mut candidate = self.local.clone();
        if self
            .config_manager
            .is_read_only(verve_config::SchemaDomain::Local)
        {
            return Err(CoreError::InvalidInput("local.toml is read-only".into()));
        }
        candidate.system_proxy_pac_url = url.clone();
        if self.sysproxy_applied {
            self.apply_proxy_target(url).await?;
        }
        let save = self
            .config_manager
            .save_local_checked(&candidate)
            .map_err(CoreError::from)
            .and_then(|outcome| match outcome {
                verve_config::SaveOutcome::Saved => Ok(()),
                verve_config::SaveOutcome::SkippedReadOnly => {
                    Err(CoreError::InvalidInput("local.toml is read-only".into()))
                }
            });
        if let Err(err) = save {
            if self.sysproxy_applied {
                let rollback = self
                    .apply_proxy_target(self.local.system_proxy_pac_url.clone())
                    .await;
                self.publish_sysproxy_readback().await;
                rollback?;
            }
            return Err(err);
        }
        self.local = candidate;
        self.snapshots
            .publish_settings(|settings| settings.local = self.local.clone());
        self.resume_sysproxy_guard();
        self.publish_sysproxy_readback().await;
        self.mark_exit_ip_stale();
        Ok(())
    }

    pub(super) async fn handle_update_sysproxy_policy(
        &mut self,
        use_default_bypass: Option<bool>,
        sysproxy_guard_enabled: Option<bool>,
        sysproxy_guard_interval_secs: Option<u64>,
        auto_disable_sysproxy_on_tun: Option<bool>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        if let Some(v) = use_default_bypass {
            candidate.use_default_bypass = v;
        }
        if let Some(v) = sysproxy_guard_enabled {
            candidate.sysproxy_guard_enabled = v;
            self.resume_sysproxy_guard();
        }
        if let Some(v) = sysproxy_guard_interval_secs {
            candidate.sysproxy_guard_interval_secs = v;
        }
        if let Some(v) = auto_disable_sysproxy_on_tun {
            candidate.auto_disable_sysproxy_on_tun = v;
        }
        candidate.normalize_and_validate()?;

        let bypass_changed = candidate.use_default_bypass != self.syncable.use_default_bypass;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.publish_bypass_diagnostics();
        if bypass_changed && self.sysproxy_applied {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }

    /// Transactional TUN toggle with Windows privilege/service gating, automatic Direct->Service
    /// promotion when the privileged service is ready, best-effort OS DNS cache flush, and full
    /// rollback of `active.yaml`, `last_known_good.yaml`, `supervisor`, `local`, and `syncable`
    /// on failure.
    pub(super) async fn handle_set_tun_enabled(&mut self, enabled: bool) -> Result<(), CoreError> {
        let prev_syncable = self.syncable.clone();
        let prev_local = self.local.clone();
        let mut candidate_local = self.local.clone();

        // Privilege gating on platforms where Direct Mode TUN requires OS elevation (e.g. Windows
        // Wintun): require either an available & compatible privileged service or elevated privileges.
        if enabled && verve_sys::PlatformCapabilities::current().requires_elevated_direct_tun() {
            let probe = probe_service_status_detailed(
                self.config.service_ipc_client.clone(),
                self.resolve_kernel_binary(),
                self.load_service_receipt(),
            )
            .await;
            let service_ready =
                matches!(probe.status, ServiceStatus::Available { .. }) && !probe.needs_repair;
            let elevated = is_process_elevated();

            if self.config.service_ipc_client.is_some() {
                self.snapshots.publish_runtime(|runtime| {
                    probe.apply_to_runtime(runtime);
                });
            }

            if candidate_local.service_mode_enabled {
                if !service_ready && !elevated {
                    let reason = if probe.needs_repair {
                        TunUnavailableReason::ServiceNeedsRepair
                    } else {
                        TunUnavailableReason::ServiceNotInstalled
                    };
                    return Err(CoreError::TunUnavailable(reason));
                }
            } else if service_ready {
                tracing::info!(
                    "privileged verve-service is ready; atomically promoting Direct mode to Service mode for TUN"
                );
                candidate_local.service_mode_enabled = true;
            } else if !elevated {
                let reason = if probe.needs_repair {
                    TunUnavailableReason::ServiceNeedsRepair
                } else {
                    TunUnavailableReason::ServiceNotInstalled
                };
                return Err(CoreError::TunUnavailable(reason));
            }
        }

        let switched_service_mode =
            candidate_local.service_mode_enabled != prev_local.service_mode_enabled;
        self.syncable.tun_enabled = enabled;
        self.local = candidate_local;

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let want_service =
                self.local.service_mode_enabled && self.config.service_ipc_client.is_some();
            let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));

            let _ = self.supervisor.refresh_running().await;
            let was_running = self.supervisor.is_running();

            let apply_res: Result<(), CoreError> = if was_running {
                if want_service != is_service {
                    // Preflight without committing so `active.yaml` / `last_known_good.yaml` are
                    // NOT mutated if `stop_supervisor` fails, and `handle_start_kernel` performs
                    // the single authoritative commit preserving the pre-change `last_known_good.yaml`.
                    match self.preflight_compile_profile(&active_id).await {
                        Ok(()) => match self.stop_supervisor().await {
                            Ok(()) => {
                                self.clear_tun_start_verification();
                                self.kernel_expected_running = false;
                                self.remove_stale_unix_socket();
                                self.snapshots.publish_runtime(|runtime| {
                                    runtime.kernel_running = false;
                                    runtime.kernel_pid = None;
                                    runtime.kernel_version = None;
                                    runtime.kernel_started_at_unix_secs = None;
                                    runtime.tun_enabled = false;
                                });
                                self.sync_supervisor_kind(self.local.service_mode_enabled);
                                match self.handle_start_kernel().await {
                                    Ok(_) => Ok(()),
                                    Err(start_err) => {
                                        // Roll back active.yaml, supervisor, local, syncable and
                                        // restore the previously running kernel so traffic recovers.
                                        self.syncable = prev_syncable.clone();
                                        self.local = prev_local.clone();
                                        let runtime_dir = self.config_manager.runtime_dir();
                                        let _ =
                                            CompilerPipeline::restore_last_known_good(&runtime_dir)
                                                .await;
                                        self.sync_supervisor_kind(prev_local.service_mode_enabled);
                                        if let Err(rollback_err) = self.handle_start_kernel().await
                                        {
                                            tracing::error!(
                                                error = %rollback_err,
                                                "rollback kernel start failed after TUN supervisor switch failure; disabling OS system proxy"
                                            );
                                            self.disable_os_sysproxy_best_effort(
                                                "tun_switch_double_failure",
                                            )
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
                                        Err(start_err)
                                    }
                                }
                            }
                            Err(stop_err) => Err(stop_err),
                        },
                        Err(err) => Err(err),
                    }
                } else {
                    self.compile_reload_and_refresh_active(&active_id, None)
                        .await
                        .map(|_| ())
                }
            } else {
                self.sync_supervisor_kind(self.local.service_mode_enabled);
                self.compile_and_commit_profile(&active_id)
                    .await
                    .map(|_| ())
            };

            if let Err(err) = apply_res {
                self.syncable = prev_syncable;
                self.local = prev_local;
                self.sync_supervisor_kind(self.local.service_mode_enabled);
                return Err(err);
            }
        } else {
            self.sync_supervisor_kind(self.local.service_mode_enabled);
        }

        // Confirm the TUN device with the live kernel (waiting inline if the start/reload above
        // armed a startup grace window). If Mihomo could not create it, revert the intent so the
        // switch, tray and next start stay consistent, and surface an actionable error instead of
        // a fake ON state.
        if enabled && let Some(reason) = self.confirm_tun_enabled_blocking().await {
            self.syncable.tun_enabled = false;
            self.clear_tun_start_verification();
            if let Some(active_id) = self.syncable.active_profile_id.clone()
                && let Err(err) = self
                    .compile_reload_and_refresh_active(&active_id, None)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed to reload kernel without TUN after TUN device creation failed"
                );
            }
            self.config_manager.save_syncable(&self.syncable)?;
            if switched_service_mode {
                self.config_manager.save_local(&self.local)?;
            }
            self.snapshots.publish_runtime(|runtime| {
                runtime.tun_enabled = false;
                runtime.set_tun_fault(
                    crate::snapshot::RuntimeFault::from_tun_unavailable(reason),
                    reason.to_string(),
                );
            });
            self.snapshots.publish_settings(|settings| {
                settings.syncable = self.syncable.clone();
                if switched_service_mode {
                    settings.local = self.local.clone();
                }
            });
            return Err(CoreError::TunUnavailable(reason));
        }

        // Optional CVR coexistence policy: turn off OS system proxy when enabling TUN (only once
        // TUN is confirmed up, so traffic is never left without either capture path).
        if enabled && self.syncable.auto_disable_sysproxy_on_tun && self.sysproxy_applied {
            if let Err(err) = self.disable_os_sysproxy().await {
                tracing::warn!(
                    error = %err,
                    "failed to auto-disable system proxy when enabling TUN"
                );
            } else {
                self.syncable.system_proxy_enabled = false;
            }
        }

        self.config_manager.save_syncable(&self.syncable)?;
        if switched_service_mode {
            self.config_manager.save_local(&self.local)?;
        }

        self.snapshots.publish_runtime(|runtime| {
            runtime.clear_tun_fault();
        });
        self.publish_sysproxy_readback().await;
        if !enabled {
            self.clear_tun_start_verification();
            self.verify_live_tun_state_readback().await;
        }
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            if switched_service_mode {
                settings.local = self.local.clone();
            }
        });

        if self.supervisor.is_running()
            && self.syncable.auto_close_connections
            && enabled != prev_syncable.tun_enabled
        {
            if let Err(err) = self.kernel.close_connection(None).await {
                tracing::warn!(
                    error = %err,
                    "auto_close_connections after TUN toggle failed"
                );
            } else {
                self.snapshots.publish_activity(|activity| {
                    activity.connections = Arc::new(Vec::new());
                });
            }
        }

        flush_dns_cache_best_effort(if enabled {
            "tun_enabled"
        } else {
            "tun_disabled"
        })
        .await;
        self.mark_exit_ip_stale();

        Ok(())
    }

    /// Transactional inbound network update with `mixed_port` / `allow_lan` / IPv6 conflict
    /// precheck and rollback.
    pub(super) async fn handle_update_network_settings(
        &mut self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.mixed_port = mixed_port;
        candidate.allow_lan = allow_lan;
        candidate.ipv6 = ipv6;
        candidate.system_proxy_bypass = system_proxy_bypass
            .into_iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();
        candidate.normalize_and_validate()?;

        let port_changed = candidate.mixed_port != self.syncable.mixed_port;
        let allow_lan_widened = !self.syncable.allow_lan && candidate.allow_lan;
        let ipv6_enabled = !self.syncable.ipv6 && candidate.ipv6;
        if (port_changed || allow_lan_widened || ipv6_enabled) && self.config.precheck_mixed_port {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            if port_changed || allow_lan_widened {
                precheck_mixed_port_available(
                    candidate.mixed_port,
                    candidate.allow_lan,
                    candidate.ipv6,
                    service_mode,
                )
                .await?;
            } else {
                precheck_mixed_port_ipv6_only(
                    candidate.mixed_port,
                    candidate.allow_lan,
                    service_mode,
                )
                .await?;
            }
        }

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.mixed_port = self.syncable.mixed_port;
        });
        self.publish_bypass_diagnostics();

        if self.sysproxy_applied {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }

    /// Transactional TUN settings update: validates, reloads kernel (rolling back on error),
    /// and persists `settings.toml` + `local.toml` only on success.
    pub(super) async fn handle_update_tun_settings(
        &mut self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.tun = tun;
        candidate_syncable.normalize_and_validate()?;

        let mut candidate_local = self.local.clone();
        candidate_local.tun_interface_name = tun_interface_name;
        candidate_local.normalize_and_validate()?;

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate_syncable);
        let prev_local = std::mem::replace(&mut self.local, candidate_local);

        if self.syncable.tun_enabled
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            self.local = prev_local;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.save_local(&self.local)?;

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            settings.local = self.local.clone();
        });

        Ok(())
    }

    /// Transactional kernel behavior settings update.
    pub(super) async fn handle_update_kernel_settings(
        &mut self,
        log_level: String,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: String,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_level = log_level;
        candidate.unified_delay = unified_delay;
        candidate.auto_close_connections = auto_close_connections;
        candidate.default_delay_test_url = default_delay_test_url;
        candidate.default_delay_test_timeout_ms = default_delay_test_timeout_ms;
        candidate.normalize_and_validate()?;

        let requires_reload = candidate.log_level != self.syncable.log_level
            || candidate.unified_delay != self.syncable.unified_delay;

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if requires_reload
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Transactional `tcp-concurrent` toggle; hits Mihomo's `PATCH /configs` fast path without
    /// reloading or dropping active connections when the kernel is running.
    pub(super) async fn handle_set_tcp_concurrent(
        &mut self,
        enabled: bool,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.tcp_concurrent = enabled;
        candidate.normalize_and_validate()?;

        let changed = candidate.tcp_concurrent != self.syncable.tcp_concurrent;
        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if changed
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Transactional domain sniffer mode update (`auto` / `on` / `off`); persists `sniffer_mode`
    /// while mirroring `dns.sniffer_enabled` for downgrade compatibility, and reloads the running
    /// kernel via `ApplyPlan::Reload`.
    pub(super) async fn handle_set_sniffer_mode(
        &mut self,
        mode: verve_config::SnifferMode,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.set_sniffer_mode(mode);
        candidate.normalize_and_validate()?;

        let effective_changed =
            candidate.effective_sniffer_mode() != self.syncable.effective_sniffer_mode();
        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if effective_changed
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Transactional `find-process-mode` update (`strict` / `always` / `off`); reloads the running
    /// kernel via `ApplyPlan::Reload` when changed.
    pub(super) async fn handle_set_find_process_mode(
        &mut self,
        mode: String,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.find_process_mode = mode;
        candidate.normalize_and_validate()?;

        let changed = candidate.find_process_mode != self.syncable.find_process_mode;
        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if changed
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Validates and persists `local.mihomo_binary_path`, updates the live preflight binary
    /// path dynamically, and publishes updated `SettingsSlice` and `RuntimeSlice`.
    pub(super) fn handle_set_mihomo_binary_path(
        &mut self,
        binary_path: Option<PathBuf>,
    ) -> Result<(), CoreError> {
        let normalized = match binary_path {
            Some(raw) => {
                let trimmed = match raw.to_str() {
                    Some(s) => PathBuf::from(s.trim()),
                    None => raw,
                };
                if trimmed.as_os_str().is_empty() {
                    None
                } else {
                    if !trimmed.exists() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path does not exist: {}",
                            trimmed.display()
                        )));
                    }
                    if !trimmed.is_file() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path is not a file: {}",
                            trimmed.display()
                        )));
                    }
                    Some(trimmed)
                }
            }
            None => None,
        };

        let mut candidate = self.local.clone();
        candidate.mihomo_binary_path = normalized;
        candidate.normalize_and_validate()?;

        if matches!(
            self.config_manager.save_local_checked(&candidate)?,
            verve_config::SaveOutcome::SkippedReadOnly
        ) {
            return Err(CoreError::InvalidInput("local.toml is read-only".into()));
        }
        self.local = candidate;

        // Clear any previous startup/override path when resetting to auto-detect so discovery
        // evaluates sibling sidecar and system PATH freshly.
        if self.local.mihomo_binary_path.is_none() {
            self.config.kernel_binary_path = None;
        }

        let resolution = self.resolve_kernel_binary_resolution();
        if let Some(resolved) = resolution.path() {
            self.notify_binary_path_updated(resolved);
        } else {
            self.notify_binary_path_updated(std::path::Path::new("mihomo"));
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution;
        });
        self.bump_service_probe_epoch();
        self.spawn_service_probe();
        Ok(())
    }

    /// Transactional DNS override settings update.
    pub(super) async fn handle_update_dns_settings(
        &mut self,
        dns: DnsConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.dns = dns;
        candidate.normalize_and_validate()?;

        if candidate.dns.enabled && candidate.dns.mode == "yaml" {
            let stripped = candidate
                .dns
                .raw_yaml
                .strip_prefix('\u{feff}')
                .unwrap_or(&candidate.dns.raw_yaml);
            let parsed: serde_json::Value = serde_yaml_ng::from_str(stripped).map_err(|err| {
                let loc = err.location();
                CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: loc.as_ref().map(serde_yaml_ng::Location::line),
                    column: loc.as_ref().map(serde_yaml_ng::Location::column),
                    message: format!("invalid DNS override YAML: {err}"),
                })
            })?;
            if !parsed.is_object() {
                return Err(CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: Some(1),
                    column: Some(1),
                    message: "DNS raw YAML override must be a YAML mapping".into(),
                }));
            }
        }

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    pub(super) fn handle_set_geo_auto_update_interval_days(
        &mut self,
        days: u32,
    ) -> Result<(), CoreError> {
        let normalized = verve_config::normalize_geo_auto_update_interval_days(days)?;
        if self.syncable.geo_auto_update_interval_days == normalized {
            return Ok(());
        }
        let mut candidate = self.syncable.clone();
        candidate.geo_auto_update_interval_days = normalized;
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) fn handle_query_dns(
        &self,
        name: String,
        record_type: String,
        reply: Option<oneshot::Sender<Result<DnsQueryResult, CoreError>>>,
    ) {
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            send_reply(
                "query_dns",
                reply,
                Err(CoreError::InvalidInput(
                    "DNS query domain name must not be empty".into(),
                )),
            );
            return;
        }
        let normalized_type = {
            let trimmed = record_type.trim();
            if trimmed.is_empty() {
                "A".to_owned()
            } else {
                trimmed.to_ascii_uppercase()
            }
        };
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel
                .query_dns(&trimmed_name, &normalized_type)
                .await
                .map_err(CoreError::from);
            send_reply("query_dns", reply, res);
        });
    }

    pub(super) fn handle_flush_fakeip_cache(
        &self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel.flush_fakeip_cache().await.map_err(CoreError::from);
            send_reply("flush_fakeip_cache", reply, res);
        });
    }

    pub(super) fn handle_flush_dns_cache(
        &self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let res = kernel.flush_dns_cache().await.map_err(CoreError::from);
            send_reply("flush_dns_cache", reply, res);
        });
    }

    /// Transactional external TCP controller settings update.
    ///
    /// Mihomo binds `external-controller` and `secret` at process startup rather than reliably
    /// re-binding them via `PUT /configs?force=true`, so when the kernel is running this compiles
    /// and preflight-validates first, then performs a full kernel restart (rolling back on error).
    pub(super) async fn handle_update_external_controller_settings(
        &mut self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.external_controller = config;
        candidate.normalize_and_validate()?;

        let addr_needs_precheck = candidate.external_controller.enabled
            && self.config.precheck_mixed_port
            && (!self.syncable.external_controller.enabled
                || candidate.external_controller.listen_addr
                    != self.syncable.external_controller.listen_addr
                || !self.supervisor.is_running());
        if addr_needs_precheck {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            precheck_external_controller_available(
                &candidate.external_controller.listen_addr,
                service_mode,
            )
            .await?;
        }

        let prev_secret = self.expected_controller_secret();
        let new_secret = (candidate.external_controller.enabled
            && !candidate.external_controller.secret.is_empty())
        .then(|| candidate.external_controller.secret.clone());

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            // Preflight without committing so `handle_restart_kernel` -> `handle_start_kernel`
            // performs the single authoritative commit and preserves the pre-change backup in
            // `last_known_good.yaml`.
            if let Err(err) = self.preflight_compile_profile(&active_id).await {
                self.syncable = prev_syncable;
                return Err(err);
            }

            let restart_res = self.handle_restart_kernel().await;
            if let Err(err) = restart_res {
                self.syncable = prev_syncable;
                self.kernel.set_secret(prev_secret);
                let runtime_dir = self.config_manager.runtime_dir();
                let _ = CompilerPipeline::restore_last_known_good(&runtime_dir).await;
                if let Err(rollback_err) = self.handle_start_kernel().await {
                    tracing::error!(
                        error = %rollback_err,
                        "rollback kernel start failed after external-controller restart failure"
                    );
                    self.disable_os_sysproxy_best_effort("ext_ctrl_rollback_failed")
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
                return Err(err);
            }
        } else {
            self.kernel.set_secret(new_secret);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Loads the advisory service installation receipt from `state.db` `kv_meta`, if present.
    pub(super) fn load_service_receipt(&self) -> Option<ServiceReceipt> {
        let (raw, _) = self
            .state_store
            .get_kv_meta(KV_META_SERVICE_RECEIPT_KEY)
            .ok()??;
        serde_json::from_str::<ServiceReceipt>(&raw).ok()
    }

    /// Persists the advisory service installation receipt in `state.db` `kv_meta` (bounded to 4 KiB).
    pub(super) fn save_service_receipt(&self, receipt: &ServiceReceipt) {
        let Ok(raw) = serde_json::to_string(receipt) else {
            return;
        };
        if raw.len() > MAX_KV_META_VALUE_BYTES {
            tracing::warn!(
                bytes = raw.len(),
                "skipping service:receipt persistence because payload exceeds kv_meta 4 KiB limit"
            );
            return;
        }
        if let Err(err) =
            self.state_store
                .set_kv_meta(KV_META_SERVICE_RECEIPT_KEY, &raw, now_unix_secs())
        {
            tracing::warn!(error = %err, "failed to persist advisory service:receipt in kv_meta");
        }
    }

    /// Removes the advisory service installation receipt from `state.db` `kv_meta`.
    pub(super) fn clear_service_receipt(&self) {
        if let Err(err) = self.state_store.delete_kv_meta(KV_META_SERVICE_RECEIPT_KEY) {
            tracing::warn!(error = %err, "failed to clear service:receipt from kv_meta");
        }
    }

    /// Dispatches `ServiceControlAction` without blocking `run_loop` on UAC elevation prompts.
    ///
    /// - `CheckStatus`: probes service metadata asynchronously and updates `RuntimeSlice`.
    /// - `Install` / `InstallAndEnableTun`: passes `--trusted-dir` for the app install directory
    ///   and the Mihomo binary's directory (plus `--allow-sha256` ONLY when the Mihomo binary is
    ///   outside a non-user-writable install directory) and the current user as `--owner`, runs
    ///   elevated install off `run_loop`, then polls service readiness up to 5 seconds. The service
    ///   runs a verified copy of the binary from its protected kernel directory; when a pinned
    ///   binary changes (for example after a kernel update) re-running `Install` re-pins it.
    ///   `InstallAndEnableTun` additionally arms `ServiceMaintenance::enable_tun_on_success` so a
    ///   healthy install atomically promotes Service Mode and enables TUN.
    /// - `Uninstall`: stops any service-supervised kernel first, disables `service_mode_enabled`,
    ///   switches back to Direct supervisor, runs elevated uninstall off `run_loop`, and refreshes
    ///   `service_status`.
    pub(super) async fn dispatch_service_action(
        &mut self,
        action: ServiceControlAction,
        reply: Option<oneshot::Sender<Result<ServiceStatus, CoreError>>>,
    ) {
        let ipc_client = self.config.service_ipc_client.clone();
        let backend = Arc::clone(&self.service_control_backend);
        let tx = self.internal_tx.clone();

        let resolved_bin = self.resolve_kernel_binary();
        let existing_receipt = self.load_service_receipt();
        match action {
            ServiceControlAction::CheckStatus => {
                let epoch = self.service_probe_epoch;
                self.snapshots.publish_runtime(|runtime| {
                    if runtime.service_busy.is_none() {
                        runtime.service_busy = Some(ServiceBusyAction::Checking);
                    }
                });
                tokio::spawn(async move {
                    let probe =
                        probe_service_status_detailed(ipc_client, resolved_bin, existing_receipt)
                            .await;
                    let status = probe.status.clone();
                    let _ = tx.send(InternalEvent::ServiceActionCompleted {
                        epoch,
                        action: ServiceControlAction::CheckStatus,
                        result: Ok(status),
                        probe: Some(probe),
                        installed_receipt: None,
                        ends_maintenance: false,
                        reply,
                    });
                });
            }
            install_action @ (ServiceControlAction::Install
            | ServiceControlAction::InstallAndEnableTun) => {
                if self.service_maintenance.is_some() {
                    send_reply(
                        "service_action",
                        reply,
                        Err(CoreError::InvalidInput(
                            "a privileged service install or uninstall is already in progress"
                                .into(),
                        )),
                    );
                    return;
                }
                let enable_tun_on_success =
                    matches!(install_action, ServiceControlAction::InstallAndEnableTun);
                let epoch = self.bump_service_probe_epoch();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.service_busy = Some(ServiceBusyAction::Installing);
                });
                // Installing or repairing stops the running service (and the kernel it
                // supervises); that drop is expected and the kernel is restarted afterwards.
                // Also auto-start after a successful install/repair when Service Mode is enabled
                // with an active profile and the kernel was blocked by a prior startup/service
                // failure.
                let service_kernel_running = self.kernel_expected_running
                    && matches!(self.supervisor, KernelSupervisor::Service(_));
                let snap = self.snapshots.snapshot();
                let runtime_snap = &snap.runtime;
                let recover_failed_start = !self.kernel_expected_running
                    && self.local.service_mode_enabled
                    && self.syncable.active_profile_id.is_some()
                    && (runtime_snap.last_error.is_some()
                        || runtime_snap.service_needs_repair
                        || matches!(
                            runtime_snap.service_status,
                            ServiceStatus::Unavailable { .. }
                        ));
                self.begin_service_maintenance(
                    service_kernel_running,
                    recover_failed_start,
                    enable_tun_on_success,
                );
                let mut trusted_dirs = Vec::new();
                let mut bin_to_hash: Option<PathBuf> = None;
                let mut pin_binary_digest = false;

                if let Ok(exe) = std::env::current_exe()
                    && let Some(install_dir) = exe.parent()
                {
                    trusted_dirs.push(install_dir.to_path_buf());
                }

                if let Some(bin) = self.resolve_kernel_binary() {
                    if let Some(parent) = bin.parent() {
                        let parent_buf = parent.to_path_buf();
                        if !trusted_dirs.contains(&parent_buf) {
                            trusted_dirs.push(parent_buf);
                        }
                    }
                    // Only pin `--allow-sha256` when the Mihomo binary resides outside a
                    // non-user-writable install directory so normal app/Mihomo upgrades inside
                    // `Program Files` never break the service allowlist. The config root is NOT
                    // trusted wholesale: only the resolved binary's directory is.
                    if bin.is_file() {
                        pin_binary_digest = !is_non_user_writable_install_dir(&bin);
                        bin_to_hash = Some(bin);
                    }
                }

                tokio::spawn(async move {
                    let mut allowed_sha256 = Vec::new();
                    let mut computed_bin_hash: Option<String> = None;
                    if let Some(bin) = bin_to_hash {
                        let bin_clone = bin.clone();
                        match tokio::task::spawn_blocking(move || {
                            std::fs::read(&bin_clone).map(|bytes| sha256_hex(&bytes))
                        })
                        .await
                        {
                            Ok(Ok(hash)) => {
                                if pin_binary_digest {
                                    allowed_sha256.push(hash.clone());
                                }
                                computed_bin_hash = Some(hash);
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    path = %bin.display(),
                                    error = %err,
                                    "failed to compute SHA-256 of mihomo binary for service install"
                                );
                            }
                            Err(_) => {}
                        }
                    }

                    if let Err(err) = backend
                        .install_service_with_options(&trusted_dirs, &allowed_sha256)
                        .await
                    {
                        let probe = probe_service_status_detailed(
                            ipc_client,
                            resolved_bin,
                            existing_receipt,
                        )
                        .await;
                        let _ = tx.send(InternalEvent::ServiceActionCompleted {
                            epoch,
                            action: install_action,
                            result: Err(err),
                            probe: Some(probe),
                            installed_receipt: None,
                            ends_maintenance: true,
                            reply,
                        });
                        return;
                    }

                    let pending_receipt = ServiceReceipt {
                        service_version: env!("CARGO_PKG_VERSION").to_owned(),
                        kernel_path: resolved_bin
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned()),
                        kernel_sha256: computed_bin_hash,
                        trusted_dirs: trusted_dirs
                            .iter()
                            .map(|dir| dir.to_string_lossy().into_owned())
                            .collect(),
                    };

                    // Poll service readiness up to 5s after installation so SCM startup completes
                    // before updating RuntimeSlice and replying to callers.
                    let probe = poll_service_ready(
                        ipc_client,
                        resolved_bin,
                        Some(pending_receipt.clone()),
                        SERVICE_INSTALL_READY_POLL_TIMEOUT,
                    )
                    .await;
                    let result = match &probe.status {
                        ServiceStatus::Available { .. } if !probe.needs_repair => {
                            Ok(probe.status.clone())
                        }
                        _ => {
                            let kind = probe.error_kind.unwrap_or(ServiceErrorKind::Unreachable);
                            let detail = match &probe.status {
                                ServiceStatus::Unavailable { reason: Some(r) } => r.clone(),
                                _ if probe.needs_repair => {
                                    "verve-service is still incompatible after install/repair"
                                        .to_owned()
                                }
                                _ => format!(
                                    "verve-service did not become ready within {}s after install",
                                    SERVICE_INSTALL_READY_POLL_TIMEOUT.as_secs()
                                ),
                            };
                            Err(CoreError::ServiceUnavailable { kind, detail })
                        }
                    };
                    let installed_receipt = result.is_ok().then_some(pending_receipt);
                    let _ = tx.send(InternalEvent::ServiceActionCompleted {
                        epoch,
                        action: install_action,
                        result,
                        probe: Some(probe),
                        installed_receipt,
                        ends_maintenance: true,
                        reply,
                    });
                });
            }
            ServiceControlAction::Uninstall => {
                if self.service_maintenance.is_some() {
                    send_reply(
                        "service_action",
                        reply,
                        Err(CoreError::InvalidInput(
                            "a privileged service install or uninstall is already in progress"
                                .into(),
                        )),
                    );
                    return;
                }
                let epoch = self.bump_service_probe_epoch();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.service_busy = Some(ServiceBusyAction::Uninstalling);
                });
                // Stop any service-supervised kernel before removing the OS service. Persisting
                // `service_mode_enabled = false` and switching back to Direct supervision are
                // deferred until uninstall actually succeeds so a cancelled UAC prompt preserves
                // the user's Service Mode configuration.
                self.begin_service_maintenance(self.kernel_expected_running, false, false);
                if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    let _ = self.supervisor.refresh_running().await;
                    if self.supervisor.is_running()
                        && let Err(err) = self.handle_stop_kernel().await
                    {
                        tracing::warn!(
                            error = %err,
                            "failed to stop service-supervised kernel before uninstall; continuing"
                        );
                    }
                }

                tokio::spawn(async move {
                    if let Err(err) = backend.uninstall_service().await {
                        let probe = probe_service_status_detailed(
                            ipc_client,
                            resolved_bin,
                            existing_receipt,
                        )
                        .await;
                        let _ = tx.send(InternalEvent::ServiceActionCompleted {
                            epoch,
                            action: ServiceControlAction::Uninstall,
                            result: Err(err),
                            probe: Some(probe),
                            installed_receipt: None,
                            ends_maintenance: true,
                            reply,
                        });
                        return;
                    }

                    let probe = probe_service_status_detailed(ipc_client, resolved_bin, None).await;
                    let status = probe.status.clone();
                    let _ = tx.send(InternalEvent::ServiceActionCompleted {
                        epoch,
                        action: ServiceControlAction::Uninstall,
                        result: Ok(status),
                        probe: Some(probe),
                        installed_receipt: None,
                        ends_maintenance: true,
                        reply,
                    });
                });
            }
        }
    }
}

/// Returns the bypass entries of `syncable` that the host OS proxy cannot express or fit within
/// the platform length limit (including extended defaults yielded due to long custom lists when
/// `use_default_bypass` is enabled).
pub(super) fn dropped_custom_bypass(syncable: &SyncableConfig) -> Vec<String> {
    resolve_sysproxy_bypass(&syncable.system_proxy_bypass, syncable.use_default_bypass).dropped
}

/// Returns `true` when the OS proxy `state` actually routes traffic through a local listener on
/// `port` (manual proxy enabled on a loopback host, not overridden by an active PAC script).
pub(super) fn os_proxy_routes_to_local_port(state: &SystemProxyState, port: u16) -> bool {
    if !state.enable || state.has_active_pac() || state.port != port {
        return false;
    }
    let host = state
        .host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Returns `true` when `binary_path` resides inside a standard non-user-writable OS install
/// directory where `--trusted-dir` alone is safe and `--allow-sha256` pinning is unnecessary.
///
/// Matches `verve-service`'s `is_protected_windows_install_path` whitelist identically on Windows
/// (`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, `%ProgramData%\Verve`).
pub(super) fn is_non_user_writable_install_dir(binary_path: &Path) -> bool {
    #[cfg(windows)]
    {
        let norm_win = |p: &Path| -> String {
            let raw = p.to_string_lossy().replace('/', "\\");
            let stripped = raw
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
                .unwrap_or(raw);
            stripped.trim_end_matches('\\').to_ascii_lowercase()
        };
        let normalized = norm_win(binary_path);
        if normalized.is_empty() {
            return false;
        }
        let mut protected_roots: Vec<String> = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(raw) = std::env::var_os(env_key)
                && !raw.is_empty()
            {
                let env_path = std::fs::canonicalize(Path::new(&raw))
                    .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
                let clean = norm_win(&env_path);
                if !clean.is_empty() && !protected_roots.contains(&clean) {
                    protected_roots.push(clean);
                }
            }
        }
        if let Some(raw) = std::env::var_os("ProgramData")
            && !raw.is_empty()
        {
            let env_path = std::fs::canonicalize(Path::new(&raw))
                .unwrap_or_else(|_| Path::new(&raw).to_path_buf());
            let clean = norm_win(&env_path);
            if !clean.is_empty() {
                let verve_pd = format!("{clean}\\verve");
                if !protected_roots.contains(&verve_pd) {
                    protected_roots.push(verve_pd);
                }
            }
        }
        protected_roots.iter().any(|root| {
            normalized == *root
                || normalized
                    .strip_prefix(root.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
        })
    }

    #[cfg(not(windows))]
    {
        let s = binary_path.to_string_lossy();
        s.starts_with("/usr/")
            || s.starts_with("/opt/")
            || s.starts_with("/Applications/")
            || s.starts_with("/Library/Application Support/Verve/")
    }
}

async fn poll_service_ready(
    client: Option<Arc<dyn ServiceIpcClient>>,
    resolved_binary: Option<PathBuf>,
    receipt: Option<ServiceReceipt>,
    max_wait: Duration,
) -> ServiceProbeResult {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        let probe =
            probe_service_status_detailed(client.clone(), resolved_binary.clone(), receipt.clone())
                .await;
        if matches!(probe.status, ServiceStatus::Available { .. }) {
            return probe;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return probe;
        }
        let sleep_for = SERVICE_INSTALL_READY_POLL_INTERVAL.min(deadline - now);
        tokio::time::sleep(sleep_for).await;
    }
}

pub(super) async fn probe_service_status_detailed(
    client: Option<Arc<dyn ServiceIpcClient>>,
    resolved_binary: Option<PathBuf>,
    receipt: Option<ServiceReceipt>,
) -> ServiceProbeResult {
    let Some(client) = client else {
        return ServiceProbeResult {
            status: ServiceStatus::Unavailable {
                reason: Some("service IPC client is not configured".into()),
            },
            service_version: None,
            needs_repair: false,
            drift_reason: None,
            error_kind: Some(ServiceErrorKind::Unreachable),
            supports_staging: false,
            last_exit_reason: None,
            restart_count: 0,
        };
    };

    match client.query_remote_service_info().await {
        Ok(info) => {
            let expected_version = env!("CARGO_PKG_VERSION");
            let version_mismatch = info
                .service_version
                .as_deref()
                .is_some_and(|v| !v.is_empty() && v != expected_version);
            let policy_drift = match (info.policy.as_ref(), resolved_binary.as_deref()) {
                (Some(policy), Some(bin_path)) => {
                    check_service_policy_drift(policy, bin_path, receipt.as_ref()).await
                }
                _ => None,
            };
            let drift_reason = if version_mismatch {
                Some(ServiceDriftReason::VersionMismatch)
            } else {
                policy_drift
            };
            let needs_repair = drift_reason.is_some();
            let error_kind = if version_mismatch {
                Some(ServiceErrorKind::UnsupportedVersion)
            } else if policy_drift.is_some() {
                Some(ServiceErrorKind::UntrustedBinary)
            } else {
                None
            };
            ServiceProbeResult {
                status: ServiceStatus::Available {
                    running_pid: if info.status.running {
                        info.status.pid
                    } else {
                        None
                    },
                },
                service_version: info.service_version,
                needs_repair,
                drift_reason,
                error_kind,
                supports_staging: info.supports_stage_runtime,
                last_exit_reason: info.last_exit_reason,
                restart_count: info.restart_count,
            }
        }
        Err(err) => {
            let kind = ServiceErrorKind::from_kernel_error(&err);
            let drift_reason = match kind {
                ServiceErrorKind::Unauthorized => Some(ServiceDriftReason::OwnerSidMismatch),
                ServiceErrorKind::UnsupportedVersion => Some(ServiceDriftReason::VersionMismatch),
                _ => None,
            };
            ServiceProbeResult {
                status: ServiceStatus::Unavailable {
                    reason: Some(err.to_string()),
                },
                service_version: None,
                needs_repair: kind.needs_service_repair(),
                drift_reason,
                error_kind: Some(kind),
                supports_staging: false,
                last_exit_reason: None,
                restart_count: 0,
            }
        }
    }
}

/// Checks whether `bin_path` is disallowed by `policy` (moved portable directory, replaced
/// user-writable binary outside `trusted_dirs`, missing SHA-256 pin, or changed binary digest)
/// and returns the exact typed [`ServiceDriftReason`].
async fn check_service_policy_drift(
    policy: &verve_kernel::RemoteServicePolicy,
    bin_path: &Path,
    receipt: Option<&ServiceReceipt>,
) -> Option<ServiceDriftReason> {
    if !policy.trusted_dirs.is_empty() {
        let in_trusted = policy
            .trusted_dirs
            .iter()
            .any(|dir| path_is_inside_dir(bin_path, dir));
        if !in_trusted {
            return Some(ServiceDriftReason::BinaryOutsideTrustedDirs);
        }
    }

    let needs_pin = bin_path.is_file() && !is_non_user_writable_install_dir(bin_path);
    if needs_pin && policy.allow_sha256.is_empty() && policy.pinned_sha256_count == 0 {
        return Some(ServiceDriftReason::UnpinnedUserWritableBinary);
    }

    let should_check_digest = bin_path.is_file()
        && (!policy.allow_sha256.is_empty()
            || (needs_pin
                && policy.pinned_sha256_count > 0
                && receipt.and_then(|r| r.kernel_sha256.as_deref()).is_some()));

    if should_check_digest {
        let bin_clone = bin_path.to_path_buf();
        let actual = tokio::task::spawn_blocking(move || {
            std::fs::read(&bin_clone)
                .ok()
                .map(|bytes| sha256_hex(&bytes))
        })
        .await
        .ok()
        .flatten();
        if let Some(hash) = actual {
            if !policy.allow_sha256.is_empty() {
                if !policy
                    .allow_sha256
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&hash))
                {
                    return Some(ServiceDriftReason::KernelDigestChanged);
                }
            } else if let Some(expected_hash) = receipt.and_then(|r| r.kernel_sha256.as_deref())
                && !expected_hash.eq_ignore_ascii_case(&hash)
            {
                return Some(ServiceDriftReason::KernelDigestChanged);
            }
        }
    }

    None
}

fn path_is_inside_dir(path: &Path, dir: &Path) -> bool {
    let norm = |p: &Path| -> String {
        let canonical = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let raw = canonical.to_string_lossy();
        #[cfg(windows)]
        {
            let clean = raw.replace('/', "\\").to_ascii_lowercase();
            clean
                .strip_prefix(r"\\?\")
                .unwrap_or(&clean)
                .trim_end_matches('\\')
                .to_owned()
        }
        #[cfg(not(windows))]
        {
            raw.trim_end_matches('/').to_owned()
        }
    };
    let p = norm(path);
    let d = norm(dir);
    if d.is_empty() {
        return false;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    p == d || (p.starts_with(&d) && p.as_bytes().get(d.len()).is_some_and(|&b| b == sep as u8))
}

/// Updates (or prepends) the top-level `mode:` scalar in a compiled `active.yaml` document
/// without running a full recompile or `mihomo -t` preflight.
pub(super) fn update_yaml_top_level_mode(yaml: &str, mode_str: &str) -> String {
    let line_ending = if yaml.contains("\r\n") { "\r\n" } else { "\n" };
    let mut replaced = false;
    let mut out = String::with_capacity(yaml.len() + 16);
    for segment in yaml.split_inclusive('\n') {
        let stripped = segment.trim_end_matches(['\r', '\n']);
        if !replaced
            && !stripped.starts_with([' ', '\t', '#'])
            && let Some(rest) = stripped.strip_prefix("mode:")
            && (rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            out.push_str("mode: ");
            out.push_str(mode_str);
            out.push_str(line_ending);
            replaced = true;
            continue;
        }
        out.push_str(segment);
    }
    if !replaced {
        let mut prefixed = String::with_capacity(yaml.len() + mode_str.len() + 10);
        prefixed.push_str("mode: ");
        prefixed.push_str(mode_str);
        prefixed.push_str(line_ending);
        prefixed.push_str(yaml);
        return prefixed;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_proxy_routes_to_local_port_requires_enabled_loopback_port_without_pac() {
        let ours = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7897,
            ..Default::default()
        };
        assert!(os_proxy_routes_to_local_port(&ours, 7897));
        assert!(!os_proxy_routes_to_local_port(&ours, 7890));
        for host in ["localhost", "::1", "[::1]"] {
            let state = SystemProxyState {
                host: host.into(),
                ..ours.clone()
            };
            assert!(os_proxy_routes_to_local_port(&state, 7897), "{host}");
        }
        let disabled = SystemProxyState {
            enable: false,
            ..ours.clone()
        };
        assert!(!os_proxy_routes_to_local_port(&disabled, 7897));
        let foreign = SystemProxyState {
            host: "10.0.0.9".into(),
            ..ours.clone()
        };
        assert!(!os_proxy_routes_to_local_port(&foreign, 7897));
        let pac = SystemProxyState {
            auto_config_url: Some("http://corp/proxy.pac".into()),
            ..ours
        };
        assert!(!os_proxy_routes_to_local_port(&pac, 7897));
    }

    #[test]
    fn non_user_writable_install_dir_handles_verbatim_prefix_and_rejects_temp() {
        #[cfg(windows)]
        {
            if let Ok(pf) = std::env::var("ProgramFiles") {
                let normal = PathBuf::from(&pf).join("Verve").join("mihomo.exe");
                let verbatim = PathBuf::from(format!(r"\\?\{}", normal.display()));
                assert!(is_non_user_writable_install_dir(&normal));
                assert!(
                    is_non_user_writable_install_dir(&verbatim),
                    "verbatim \\\\?\\ prefix must be stripped before matching protected install dir"
                );
            }
            if let Ok(pd) = std::env::var("ProgramData") {
                let pd_verve = PathBuf::from(&pd).join("Verve").join("mihomo.exe");
                let pd_other = PathBuf::from(&pd).join("OtherApp").join("mihomo.exe");
                assert!(is_non_user_writable_install_dir(&pd_verve));
                assert!(!is_non_user_writable_install_dir(&pd_other));
            }
            assert!(!is_non_user_writable_install_dir(Path::new(
                r"D:\Apps\Verve\mihomo.exe"
            )));
            let temp_bin = std::env::temp_dir()
                .join("verve-user-bin")
                .join("mihomo.exe");
            assert!(!is_non_user_writable_install_dir(&temp_bin));
        }

        #[cfg(not(windows))]
        {
            assert!(is_non_user_writable_install_dir(Path::new(
                "/usr/local/bin/mihomo"
            )));
            assert!(!is_non_user_writable_install_dir(Path::new(
                "/tmp/user/mihomo"
            )));
        }
    }
}
