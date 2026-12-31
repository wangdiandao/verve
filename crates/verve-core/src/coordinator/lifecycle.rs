//! Kernel process lifecycle, transactional reload/rollback, crash watchdog, boot sequence,
//! session-ending cleanup, and shutdown.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use verve_compiler::{CommittedConfig, CompilerPipeline};
use verve_config::LocalMachineConfig;
use verve_kernel::{
    ControlEndpoint, DaemonIpcSupervisor, DirectProcessSupervisor, KernelError, KernelSupervisor,
    ProxyKernel, ProxyTopology,
};
use verve_kernel_mihomo::{MihomoBinaryResolution, resolve_mihomo_binary};
use verve_sys::WindowsServiceScmState;

use crate::coordinator::apply::{ApplyPlan, patch_touches_tun, plan_config_apply};
use crate::coordinator::network::probe_service_status_detailed;
use crate::coordinator::recovery::is_permanent_start_error;
use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs};
use crate::error::{CoreError, TunUnavailableReason};
use crate::service_ipc::ServiceErrorKind;
use crate::snapshot::{KernelRecoveryState, KernelTransitionState, ServiceStatus};

/// Number of consecutive watchdog supervisor IPC failures (with unresponsive Mihomo control plane)
/// before confirming kernel/service loss and disabling OS System Proxy.
pub(super) const WATCHDOG_IPC_FAILURE_THRESHOLD: u32 = 3;

/// Per-probe fallback timeout when checking Mihomo's control plane during a service IPC hiccup.
const WATCHDOG_CONTROL_PLANE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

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

/// Backoff delays between non-blocking cold-boot `verve-service` pipe readiness retries
/// (`500ms, 1s, 2s, 2s, 3s, 3s, 4s`), capped overall by [`BOOT_SERVICE_RETRY_MAX_WINDOW`].
pub(super) const BOOT_SERVICE_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(3),
    Duration::from_secs(4),
];

/// Hard total window for cold-boot `verve-service` pipe readiness retries (25 s).
pub(super) const BOOT_SERVICE_RETRY_MAX_WINDOW: Duration = Duration::from_secs(25);

/// Maximum system uptime (`GetTickCount64`) during which an `AutoStart` service still in SCM
/// `Stopped` state is treated as a cold-boot startup race rather than a dead service.
pub(super) const COLD_BOOT_UPTIME_THRESHOLD: Duration = Duration::from_secs(120);

/// Tracks an active non-blocking cold-boot `verve-service` pipe readiness retry schedule.
#[derive(Debug, Clone)]
pub(crate) struct BootServiceRetryState {
    pub(super) deadline: tokio::time::Instant,
    pub(super) next_attempt: tokio::time::Instant,
    pub(super) attempt_index: usize,
}

/// Returns `true` when an unprivileged Windows SCM observation indicates `verve-service` is still
/// starting during cold boot and warrants bounded non-blocking pipe retries.
pub(super) const fn should_retry_boot_service(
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

fn is_service_pipe_not_ready_kernel_error(err: &KernelError) -> bool {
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

fn is_service_pipe_not_ready_error(err: &CoreError) -> bool {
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

/// Tracks an active non-blocking TUN startup/reload verification grace window.
#[derive(Debug, Clone, Copy)]
pub(super) struct TunStartVerifyState {
    pub(super) deadline: tokio::time::Instant,
    pub(super) next_poll: tokio::time::Instant,
    /// Whether at least one probe during this grace window explicitly saw `tun.enable == false`.
    pub(super) confirmed_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TunProbeOutcome {
    Up,
    Down,
    ProbeFailed,
}

/// Hard total deadline for OS session-ending (logoff/shutdown) cleanup so Windows never kills the
/// process before OS System Proxy is restored.
const SESSION_ENDING_HARD_DEADLINE: Duration = Duration::from_secs(2);

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Records that the running kernel fell back to (or kept) its previous valid configuration
    /// because compiling or reloading the new configuration failed.
    pub(super) fn set_running_previous_revision(&self, reason: String) {
        self.snapshots.publish_runtime(|runtime| {
            runtime.running_previous_revision = Some(reason);
        });
    }

    /// Clears the previous-revision fallback notice once a new configuration is applied or the
    /// kernel starts/stops cleanly.
    pub(super) fn clear_running_previous_revision(&self) {
        if self
            .snapshots
            .snapshot()
            .runtime
            .running_previous_revision
            .is_some()
        {
            self.snapshots.publish_runtime(|runtime| {
                runtime.running_previous_revision = None;
            });
        }
    }

    /// Returns the expected Mihomo controller Bearer secret derived from current `syncable` settings.
    pub(super) fn expected_controller_secret(&self) -> Option<String> {
        (self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty())
        .then(|| self.syncable.external_controller.secret.clone())
    }

    /// Advances the monotonic service-probe epoch so in-flight `ServiceProbe` / `CheckStatus`
    /// results captured prior to this lifecycle transition are ignored upon arrival.
    pub(super) fn bump_service_probe_epoch(&mut self) -> u64 {
        self.service_probe_epoch = self.service_probe_epoch.wrapping_add(1);
        self.service_probe_epoch
    }

    /// Spawns a background probe of `verve-service` metadata and publishes the result to `RuntimeSlice`.
    pub(super) fn spawn_service_probe(&self) {
        if let Some(client) = self.config.service_ipc_client.clone() {
            let tx = self.internal_tx.clone();
            let epoch = self.service_probe_epoch;
            let resolved_bin = self.resolve_kernel_binary();
            let receipt = self.load_service_receipt();
            tokio::spawn(async move {
                let probe =
                    probe_service_status_detailed(Some(client), resolved_bin, receipt).await;
                let _ = tx.send(InternalEvent::ServiceProbe { epoch, probe });
            });
        }
    }

    /// Returns the next scheduled cold-boot `verve-service` retry instant, if armed.
    pub(super) fn boot_service_retry_next_attempt(&self) -> Option<tokio::time::Instant> {
        self.boot_service_retry.as_ref().map(|s| s.next_attempt)
    }

    /// Cancels any active cold-boot `verve-service` retry schedule.
    pub(super) fn cancel_boot_service_retry(&mut self, reset_transition_if_starting: bool) {
        if self.boot_service_retry.take().is_some()
            && reset_transition_if_starting
            && self.snapshots.snapshot().runtime.kernel_transition
                == KernelTransitionState::Starting
        {
            self.set_kernel_transition(KernelTransitionState::Idle);
        }
    }

    fn boot_service_retry_delays(&self) -> &[Duration] {
        self.config
            .boot_service_retry_delays_override
            .as_deref()
            .unwrap_or(BOOT_SERVICE_RETRY_BACKOFFS)
    }

    fn boot_service_retry_max_window(&self) -> Duration {
        self.config
            .boot_service_retry_max_window_override
            .unwrap_or(BOOT_SERVICE_RETRY_MAX_WINDOW)
    }

    async fn try_arm_boot_service_retry(&mut self, err: &CoreError) -> bool {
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
        let max_window = self.boot_service_retry_max_window();
        let Some(&first_delay) = self.boot_service_retry_delays().first() else {
            return false;
        };
        if max_window.is_zero() {
            return false;
        }
        let now = tokio::time::Instant::now();
        let deadline = now + max_window;
        let next_attempt = (now + first_delay).min(deadline);
        tracing::info!(
            ?scm_state,
            uptime_secs = uptime.as_secs(),
            delay_ms = u64::try_from(first_delay.as_millis()).unwrap_or(u64::MAX),
            max_window_secs = max_window.as_secs(),
            error = %err,
            "verve-service pipe not ready during cold boot; scheduling non-blocking retry"
        );
        self.boot_service_retry = Some(BootServiceRetryState {
            deadline,
            next_attempt,
            attempt_index: 1,
        });
        self.set_kernel_transition(KernelTransitionState::Starting);
        true
    }

    async fn try_reschedule_boot_service_retry(
        &mut self,
        state: BootServiceRetryState,
        err: &CoreError,
    ) -> bool {
        let Some((scm_state, uptime)) =
            probe_boot_service_scm(self.config.boot_service_scm_probe.clone()).await
        else {
            return false;
        };
        if !should_retry_boot_service(scm_state, uptime) {
            tracing::info!(
                ?scm_state,
                uptime_secs = uptime.as_secs(),
                "stopping cold-boot service pipe retries after SCM state changed"
            );
            return false;
        }
        let now = tokio::time::Instant::now();
        if now >= state.deadline {
            return false;
        }
        let Some(&delay) = self.boot_service_retry_delays().get(state.attempt_index) else {
            return false;
        };
        let next_attempt = (now + delay).min(state.deadline);
        tracing::debug!(
            attempt = state.attempt_index + 1,
            ?scm_state,
            delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            error = %err,
            "verve-service pipe still not ready; scheduling next cold-boot retry"
        );
        self.boot_service_retry = Some(BootServiceRetryState {
            deadline: state.deadline,
            next_attempt,
            attempt_index: state.attempt_index + 1,
        });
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
    pub(super) async fn poll_boot_service_retry(&mut self) {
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

        match self.bootstrap_runtime_inner(true).await {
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
                if is_service_pipe_not_ready_error(&err)
                    && self
                        .try_reschedule_boot_service_retry(state.clone(), &err)
                        .await
                {
                    return;
                }
                self.set_kernel_transition(KernelTransitionState::Idle);
                let final_err = if is_service_pipe_not_ready_error(&err) {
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
    pub(super) async fn handle_bootstrap_runtime(&mut self) -> Result<(), CoreError> {
        self.cancel_boot_service_retry(false);
        match self.bootstrap_runtime_inner(true).await {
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
                    if self.try_arm_boot_service_retry(&err).await {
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

    async fn bootstrap_runtime_inner(
        &mut self,
        defer_unreachable_for_boot_retry: bool,
    ) -> Result<(), CoreError> {
        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            match self.supervisor.refresh_running().await {
                Ok(_) => {
                    if self.reconcile_existing_running_kernel().await?.is_some() {
                        return Ok(());
                    }
                }
                Err(err)
                    if defer_unreachable_for_boot_retry
                        && self.syncable.active_profile_id.is_some()
                        && is_service_pipe_not_ready_kernel_error(&err) =>
                {
                    return Err(CoreError::Kernel(err));
                }
                Err(_) => {}
            }
        }

        if self.syncable.active_profile_id.is_some() && !self.supervisor.is_running() {
            self.handle_start_kernel_mode(defer_unreachable_for_boot_retry)
                .await?;
        } else if self.supervisor.is_running()
            && self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
        {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }

    /// Reconciles live supervisor state against `RuntimeSlice` before attempting a fresh start.
    ///
    /// - If `RuntimeSlice` already reports the kernel running, returns [`KernelError::AlreadyRunning`].
    /// - If the supervisor reports a live PID while `RuntimeSlice` reports stopped (for example an
    ///   already-running `verve-service` kernel after app restart), syncs the kernel control
    ///   endpoint and Bearer secret, reconciles/reloads current compiled `active.yaml` so runtime
    ///   config never diverges from `settings.toml`, and adopts the live process; or stops an
    ///   unresponsive orphan so a clean start can proceed.
    async fn reconcile_existing_running_kernel(&mut self) -> Result<Option<u32>, CoreError> {
        let Some(pid) = self.supervisor.pid() else {
            return Ok(None);
        };

        if self.snapshots.snapshot().runtime.kernel_running {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning { pid }));
        }

        // Sync control-plane endpoint & secret with the adopted supervisor before probing.
        if let Some(raw_ep) = self.supervisor.ctrl_endpoint() {
            let adopted_ep = parse_control_endpoint(raw_ep);
            if adopted_ep != self.config.control_endpoint {
                tracing::info!(
                    old_endpoint = %self.config.control_endpoint.as_str_lossy(),
                    adopted_endpoint = %adopted_ep.as_str_lossy(),
                    "syncing kernel client endpoint with adopted supervisor endpoint"
                );
                self.config.control_endpoint = adopted_ep.clone();
            }
            self.kernel.set_endpoint(adopted_ep);
        }
        self.kernel.set_secret(self.expected_controller_secret());

        if self.kernel.fetch_proxies().await.is_ok() {
            tracing::info!(
                pid,
                "adopted live kernel process whose state was not yet reflected in RuntimeSlice"
            );
            // Reconcile/reload current compiled `active.yaml` so runtime config never diverges
            // from `settings.toml` after an app restart or crash recovery.
            if let Some(active_id) = self.syncable.active_profile_id.clone() {
                match self.compile_and_commit_profile(&active_id).await {
                    Ok((_profile, committed)) => {
                        if let Err(err) = self.reload_or_rollback_active(&committed).await {
                            tracing::warn!(
                                pid,
                                profile_id = %active_id,
                                error = %err,
                                "failed to reconcile adopted kernel with active.yaml; keeping live kernel"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            pid,
                            profile_id = %active_id,
                            error = %err,
                            "failed to compile active.yaml during kernel adoption reconciliation"
                        );
                        self.set_running_previous_revision(err.to_string());
                    }
                }
            }
            self.publish_kernel_running_and_sync(pid).await;
            return Ok(Some(pid));
        }

        tracing::warn!(
            pid,
            "detected unresponsive orphaned kernel process in supervisor; stopping before restart"
        );
        if let Err(err) = self.stop_supervisor().await {
            tracing::warn!(
                pid,
                error = %err,
                "failed to stop unresponsive orphaned kernel process"
            );
        }
        let _ = self.supervisor.refresh_running().await;
        if let Some(still_pid) = self.supervisor.pid() {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning {
                pid: still_pid,
            }));
        }

        Ok(None)
    }

    pub(super) async fn publish_kernel_running_and_sync(&mut self, pid: u32) {
        let kernel_version = self.kernel.fetch_version().await.ok().flatten();
        let started_at = now_unix_secs();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));

        // Publish running state BEFORE non-fatal initial topology refresh so a transient proxy
        // fetch error can never leave an orphaned running kernel invisible to the UI.
        self.kernel_expected_running = true;
        self.watchdog_consecutive_ipc_failures = 0;
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = true;
            runtime.kernel_pid = Some(pid);
            runtime.kernel_version = kernel_version;
            runtime.kernel_started_at_unix_secs =
                runtime.kernel_started_at_unix_secs.or(Some(started_at));
            // A running kernel ends any pending crash recovery.
            runtime.kernel_recovery = KernelRecoveryState::Idle;
            runtime.control_endpoint = Some(self.config.control_endpoint.clone());
            if is_service {
                runtime.service_status = ServiceStatus::Available {
                    running_pid: Some(pid),
                };
                runtime.service_error_kind = None;
                runtime.service_needs_repair = false;
                runtime.set_service_last_exit_reason(None);
            }
            runtime.clear_kernel_fault();
        });

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            self.apply_saved_selections(&active_id).await;
        }
        if let Err(err) = self.refresh_proxies_internal().await {
            tracing::warn!(
                error = %err,
                "initial proxy topology refresh after kernel start failed (kernel remains running)"
            );
        }

        // Publish the TUN switch from Mihomo's live state rather than the configured intent, so a
        // device that could not be created (missing privileges, adapter conflict) never shows ON.
        // If Wintun/TUN is still coming up (common on Windows cold boot), arm a non-blocking grace
        // window instead of stalling system proxy takeover or emitting premature errors.
        self.begin_tun_start_verification().await;

        // Re-apply desired OS system proxy intent now that the kernel is ready to accept traffic.
        if self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
            && let Err(err) = self.apply_os_sysproxy_enabled().await
        {
            tracing::warn!(
                error = %err,
                "failed to apply desired system proxy after kernel start"
            );
            self.snapshots.publish_runtime(|r| r.set_core_error(&err));
        }
    }

    /// Publishes an updated [`KernelTransitionState`] only when it differs from the snapshot.
    pub(super) fn set_kernel_transition(&self, next: KernelTransitionState) {
        if self.snapshots.snapshot().runtime.kernel_transition != next {
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_transition = next;
            });
        }
    }

    /// Publishes an updated `tun_verifying` flag only when it differs from the snapshot.
    fn set_tun_verifying(&self, verifying: bool) {
        if self.snapshots.snapshot().runtime.tun_verifying != verifying {
            self.snapshots.publish_runtime(|runtime| {
                runtime.tun_verifying = verifying;
            });
        }
    }

    pub(super) async fn handle_start_kernel(&mut self) -> Result<u32, CoreError> {
        self.cancel_boot_service_retry(false);
        self.pending_network_boot_retry = false;
        self.handle_start_kernel_mode(false).await
    }

    async fn handle_start_kernel_mode(
        &mut self,
        defer_unreachable_for_boot_retry: bool,
    ) -> Result<u32, CoreError> {
        let owns_transition =
            self.snapshots.snapshot().runtime.kernel_transition == KernelTransitionState::Idle;
        if owns_transition {
            self.set_kernel_transition(KernelTransitionState::Starting);
        }
        let res = self
            .handle_start_kernel_inner(defer_unreachable_for_boot_retry)
            .await;
        let keep_starting_for_boot_retry = defer_unreachable_for_boot_retry
            && res.as_ref().is_err_and(is_service_pipe_not_ready_error);
        if owns_transition && !keep_starting_for_boot_retry {
            self.set_kernel_transition(KernelTransitionState::Idle);
        }
        res
    }

    async fn handle_start_kernel_inner(
        &mut self,
        defer_unreachable_for_boot_retry: bool,
    ) -> Result<u32, CoreError> {
        self.bump_service_probe_epoch();
        let _ = self.supervisor.refresh_running().await;
        if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
            return Ok(adopted_pid);
        }

        self.sync_supervisor_kind(self.local.service_mode_enabled);

        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            let _ = self.supervisor.refresh_running().await;
            if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
                return Ok(adopted_pid);
            }
        }

        // Apply any `.pending` GeoData updates staged while Mihomo held live `mmap` locks.
        let _ = self.apply_pending_geo_updates_blocking().await;

        let resolution = self.resolve_kernel_binary_resolution();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution.clone();
        });
        let bin_path = resolution
            .into_path()
            .ok_or(CoreError::KernelBinaryNotFound)?;
        self.notify_binary_path_updated(&bin_path);

        // Precheck mixed_port (and IPv6 / external controller when enabled) before launching the
        // kernel so port conflicts produce an actionable error immediately instead of failing
        // obscurely inside Mihomo.
        if self.config.precheck_mixed_port {
            let service_mode = matches!(self.supervisor, KernelSupervisor::Service(_));
            precheck_mixed_port_available(
                self.syncable.mixed_port,
                self.syncable.allow_lan,
                self.syncable.ipv6,
                service_mode,
            )
            .await?;
            if self.syncable.external_controller.enabled {
                precheck_external_controller_available(
                    &self.syncable.external_controller.listen_addr,
                    service_mode,
                )
                .await?;
            }
        }

        // Always recompile `active.yaml` fresh whenever an active profile is selected so changes
        // made while stopped (ports, secret, TUN, DNS, overrides, profile edits) are guaranteed
        // to be reflected before Mihomo boots.
        let active_path = if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let (_profile, committed) = self.compile_and_commit_profile(&active_id).await?;
            committed.active_path
        } else {
            let path = self.config_manager.runtime_dir().join("active.yaml");
            if !path.exists() {
                return Err(CoreError::NoActiveProfile);
            }
            path
        };

        // Always sync controller secret unconditionally (including `None` when cleared).
        self.kernel.set_secret(self.expected_controller_secret());
        self.kernel
            .set_endpoint(self.config.control_endpoint.clone());

        self.remove_stale_unix_socket();

        let runtime_dir = self.config_manager.runtime_dir();
        let pid = match self
            .supervisor
            .start(&bin_path, &runtime_dir, &active_path)
            .await
        {
            Ok(pid) => pid,
            Err(err) => {
                if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    if defer_unreachable_for_boot_retry
                        && is_service_pipe_not_ready_kernel_error(&err)
                    {
                        return Err(CoreError::Kernel(err));
                    }
                    let kind = ServiceErrorKind::from_kernel_error(&err);
                    let needs_repair = kind.needs_service_repair();
                    let reason = err.to_string();
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.service_error_kind = Some(kind);
                        runtime.service_needs_repair = needs_repair;
                        if matches!(
                            kind,
                            ServiceErrorKind::Unreachable
                                | ServiceErrorKind::Timeout
                                | ServiceErrorKind::UnsupportedVersion
                                | ServiceErrorKind::Unauthorized
                        ) {
                            runtime.service_status = ServiceStatus::Unavailable {
                                reason: Some(reason.clone()),
                            };
                        }
                    });
                }
                return Err(CoreError::Kernel(err));
            }
        };

        if let Err(err) = self.wait_for_control_plane().await {
            if let Err(stop_err) = self.stop_supervisor().await {
                tracing::warn!(
                    error = %stop_err,
                    "failed to stop kernel after startup control-plane failure"
                );
            }
            let _ = self.supervisor.refresh_running().await;
            self.remove_stale_unix_socket();
            self.clear_tun_start_verification();
            self.kernel_expected_running = false;
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_running = false;
                runtime.kernel_pid = None;
                runtime.kernel_version = None;
                runtime.kernel_started_at_unix_secs = None;
                runtime.tun_enabled = false;
                runtime.running_previous_revision = None;
                runtime.set_core_error(&err);
            });
            return Err(err);
        }

        self.clear_running_previous_revision();
        self.bump_service_probe_epoch();
        self.publish_kernel_running_and_sync(pid).await;
        self.mark_exit_ip_stale();
        Ok(pid)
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
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.watchdog_consecutive_ipc_failures = 0;

        // ALWAYS disable/restore OS System Proxy before stopping Mihomo so browsers/OS traffic
        // are never blackholed against a dead local port (preserving desired `syncable` intent).
        self.disable_os_sysproxy_best_effort("stop_kernel").await;

        let _ = self.supervisor.refresh_running().await;
        let stop_res = self.stop_supervisor().await;
        self.remove_stale_unix_socket();

        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
            runtime.tun_enabled = false;
            runtime.running_previous_revision = None;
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

    /// Periodic watchdog detecting unexpected kernel crashes/exits or lost service connections.
    ///
    /// Immediately disables/restores OS system proxy if applied so user internet is never
    /// blackholed against a dead local port, while preserving desired `syncable.system_proxy_enabled`.
    pub(super) async fn check_kernel_liveness(&mut self) {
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

    pub(super) async fn handle_confirmed_kernel_loss(
        &mut self,
        loss_msg: String,
        service_failure: Option<(ServiceErrorKind, String)>,
    ) {
        let was_tun_active = self.snapshots.snapshot().runtime.tun_enabled;
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.watchdog_consecutive_ipc_failures = 0;

        self.disable_os_sysproxy_best_effort("watchdog_kernel_loss")
            .await;
        self.remove_stale_unix_socket();
        self.clear_proxies_slice();
        self.clear_live_telemetry_rates();
        self.mark_exit_ip_stale();

        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
            runtime.tun_enabled = false;
            runtime.running_previous_revision = None;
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

    /// Compiles, preflight-validates, commits `active.yaml` (backing up `last_known_good.yaml`),
    /// and if the kernel is running applies it with the cheapest safe method:
    ///
    /// - unchanged runtime config: nothing is sent to the kernel;
    /// - only patchable keys changed (ports, mode, log level, LAN, IPv6, TUN sub-keys): an
    ///   in-place `PATCH /configs` that keeps rules, selections, and connections;
    /// - anything else (or a failed/unsupported PATCH): a transactional reload that automatically
    ///   rolls back to `last_known_good.yaml` if `reload_config` fails.
    ///
    /// A transient post-reload proxy-topology fetch error is logged as a warning and does NOT
    /// return `Err`, preventing callers from rolling back `self.syncable` out of sync with the
    /// already-reloaded Mihomo instance.
    pub(super) async fn compile_reload_and_refresh_active(
        &mut self,
        profile_id: &str,
        post_reload_secret: Option<Option<String>>,
    ) -> Result<CommittedConfig, CoreError> {
        let previous_yaml = if self.supervisor.is_running() {
            tokio::fs::read_to_string(self.config_manager.runtime_dir().join("active.yaml"))
                .await
                .ok()
        } else {
            None
        };
        let (_profile, committed) = match self.compile_and_commit_profile(profile_id).await {
            Ok(res) => res,
            Err(err) => {
                if self.supervisor.is_running() {
                    self.set_running_previous_revision(err.to_string());
                }
                return Err(err);
            }
        };
        self.apply_committed_and_refresh_active(
            profile_id,
            previous_yaml.as_deref(),
            &committed,
            post_reload_secret,
        )
        .await?;
        Ok(committed)
    }

    /// Applies an already committed `active.yaml` to the running kernel (using the cheapest safe
    /// `Noop` / `PATCH /configs` / transactional `PUT /configs` plan), reapplies saved node
    /// selections, refreshes proxy topology, and verifies live TUN state.
    pub(super) async fn apply_committed_and_refresh_active(
        &mut self,
        profile_id: &str,
        previous_yaml: Option<&str>,
        committed: &CommittedConfig,
        post_reload_secret: Option<Option<String>>,
    ) -> Result<(), CoreError> {
        // A configuration change gives a crashing kernel a fresh automatic-restart budget.
        self.crash_tracker.reset();
        if self.supervisor.is_running() {
            let plan = previous_yaml.map_or(ApplyPlan::Reload, |old| {
                plan_config_apply(old, &committed.yaml)
            });
            let wait_for_tun = self.apply_committed_config(plan, committed).await?;
            if let Some(secret) = post_reload_secret {
                self.kernel.set_secret(secret);
            }
            self.apply_saved_selections(profile_id).await;
            if let Err(err) = self.refresh_proxies_internal().await {
                tracing::warn!(
                    profile_id,
                    error = %err,
                    "post-reload proxy topology refresh failed transiently; keeping applied config"
                );
            }
            // Mihomo applies `PUT /configs` synchronously, so the TUN state is final here; a
            // patched TUN device may still be coming up and uses the non-blocking grace window.
            if wait_for_tun {
                self.begin_tun_start_verification().await;
            } else {
                self.verify_live_tun_state_readback().await;
            }
        } else if let Some(secret) = post_reload_secret {
            self.kernel.set_secret(secret);
        }
        Ok(())
    }

    /// Applies an already committed `active.yaml` to the running kernel according to `plan`.
    ///
    /// Returns whether the TUN device was patched in place (so callers wait for it).
    async fn apply_committed_config(
        &mut self,
        plan: ApplyPlan,
        committed: &CommittedConfig,
    ) -> Result<bool, CoreError> {
        match plan {
            ApplyPlan::Noop => {
                tracing::debug!("runtime config unchanged; skipping kernel reload");
                self.clear_running_previous_revision();
                Ok(false)
            }
            ApplyPlan::Patch(body) => match self.kernel.patch_config(&body).await {
                Ok(()) => {
                    let keys: Vec<&str> = body
                        .as_object()
                        .map(|map| map.keys().map(String::as_str).collect())
                        .unwrap_or_default();
                    tracing::info!(?keys, "applied runtime config change via PATCH /configs");
                    // In Service Mode, keep the service-private `active.yaml` staged in sync with
                    // the patched live kernel so subsequent restarts or rollbacks never regress.
                    if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                        let runtime_dir = self.config_manager.runtime_dir();
                        if let Err(err) = self
                            .supervisor
                            .stage_runtime(&committed.active_path, &runtime_dir)
                            .await
                        {
                            tracing::warn!(
                                error = %err,
                                "failed to re-stage service active.yaml after PATCH /configs"
                            );
                        }
                    }
                    self.clear_running_previous_revision();
                    Ok(patch_touches_tun(&body))
                }
                Err(KernelError::Unsupported(_)) => {
                    self.reload_or_rollback_active(committed).await?;
                    Ok(false)
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "PATCH /configs failed; falling back to a full transactional reload"
                    );
                    self.reload_or_rollback_active(committed).await?;
                    Ok(false)
                }
            },
            ApplyPlan::Reload => {
                self.reload_or_rollback_active(committed).await?;
                Ok(false)
            }
        }
    }

    /// Applies `committed.active_path` to the running kernel:
    ///
    /// - In Service Mode with v2 staging support, calls `StageRuntime` first and passes the
    ///   **staged** config path to `PUT /configs?force=true`; if staging or hot-reload fails,
    ///   falls back to a clean kernel restart before rolling back `last_known_good.yaml`.
    /// - In Direct Mode (or non-staging service clients), calls `kernel.reload_config` directly
    ///   and rolls back `last_known_good.yaml` on error.
    pub(super) async fn reload_or_rollback_active(
        &mut self,
        committed: &CommittedConfig,
    ) -> Result<(), CoreError> {
        let runtime_dir = self.config_manager.runtime_dir();

        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            match self
                .supervisor
                .stage_runtime(&committed.active_path, &runtime_dir)
                .await
            {
                Ok(Some(staged)) => match self.kernel.reload_config(&staged.config_path).await {
                    Ok(()) => {
                        self.clear_running_previous_revision();
                        return Ok(());
                    }
                    Err(reload_err) => {
                        tracing::warn!(
                            error = %reload_err,
                            staged_path = %staged.config_path.display(),
                            "staged service hot-reload failed; falling back to clean restart"
                        );
                        if self
                            .try_clean_restart_service_config(&committed.active_path)
                            .await
                            .is_ok()
                        {
                            self.clear_running_previous_revision();
                            return Ok(());
                        }
                        self.restore_and_reapply_last_known_good(committed, &reload_err)
                            .await;
                        return Err(CoreError::Kernel(reload_err));
                    }
                },
                Ok(None) => {
                    // Service client/mock does not implement StageRuntime; reload directly below.
                }
                Err(stage_err) => {
                    tracing::warn!(
                        error = %stage_err,
                        "service StageRuntime failed; falling back to clean restart"
                    );
                    if self
                        .try_clean_restart_service_config(&committed.active_path)
                        .await
                        .is_ok()
                    {
                        self.clear_running_previous_revision();
                        return Ok(());
                    }
                    self.restore_and_reapply_last_known_good(committed, &stage_err)
                        .await;
                    return Err(CoreError::Kernel(stage_err));
                }
            }
        }

        match self.kernel.reload_config(&committed.active_path).await {
            Ok(()) => {
                self.clear_running_previous_revision();
                Ok(())
            }
            Err(reload_err) => {
                self.restore_and_reapply_last_known_good(committed, &reload_err)
                    .await;
                Err(CoreError::Kernel(reload_err))
            }
        }
    }

    async fn try_clean_restart_service_config(
        &mut self,
        config_path: &Path,
    ) -> Result<u32, CoreError> {
        let restart_res = self.supervisor.restart_remote(Some(config_path)).await;
        let pid = match restart_res {
            Ok(pid) => pid,
            Err(_) => {
                let bin_path = self
                    .resolve_kernel_binary()
                    .ok_or(CoreError::KernelBinaryNotFound)?;
                let _ = self.stop_supervisor().await;
                let runtime_dir = self.config_manager.runtime_dir();
                self.supervisor
                    .start(&bin_path, &runtime_dir, config_path)
                    .await?
            }
        };
        self.wait_for_control_plane().await?;
        let kernel_version = self.kernel.fetch_version().await.ok().flatten();
        let started_at = now_unix_secs();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = true;
            runtime.kernel_pid = Some(pid);
            runtime.kernel_version = kernel_version;
            runtime.kernel_started_at_unix_secs = Some(started_at);
            runtime.service_status = ServiceStatus::Available {
                running_pid: Some(pid),
            };
        });
        self.telemetry.reconnect_all();
        // A clean restart re-creates the TUN device; wait for it via the startup grace window.
        self.begin_tun_start_verification().await;
        Ok(pid)
    }

    pub(super) fn publish_compiled_metadata(&mut self, yaml: &str, profile: Option<&str>) {
        let (relays, rules, files) =
            super::apply::compiled_metadata(&self.config_manager.runtime_dir(), yaml, profile);
        self.compiled_dialer_proxies = relays;
        self.rule_files = files;
        self.snapshots
            .publish_profiles(|p| p.compiled_rules = rules);
    }

    async fn restore_and_reapply_last_known_good(
        &mut self,
        committed: &CommittedConfig,
        original_err: &KernelError,
    ) {
        let runtime_dir = self.config_manager.runtime_dir();
        let restored_path = if committed.backup_path.is_some() {
            match CompilerPipeline::restore_last_known_good(&runtime_dir).await {
                Ok(path) => Some(path),
                Err(rb_err) => {
                    tracing::error!(
                        original_error = %original_err,
                        rollback_error = %rb_err,
                        "failed to restore last_known_good.yaml after reload failure"
                    );
                    None
                }
            }
        } else {
            None
        };

        let previous = match &restored_path {
            Some(path) => tokio::fs::read_to_string(path).await.unwrap_or_default(),
            None => String::new(),
        };
        let profile = self.syncable.active_profile_id.clone();
        self.publish_compiled_metadata(&previous, profile.as_deref());
        let still_running = self.supervisor.refresh_running().await.unwrap_or(false);
        let mut recovered = false;

        if let Some(ref restored) = restored_path {
            if still_running {
                let reload_target = if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    match self.supervisor.stage_runtime(restored, &runtime_dir).await {
                        Ok(Some(staged)) => staged.config_path,
                        _ => restored.clone(),
                    }
                } else {
                    restored.clone()
                };

                if self.kernel.reload_config(&reload_target).await.is_ok() {
                    tracing::warn!(
                        error = %original_err,
                        "rolled back active.yaml to last_known_good.yaml after kernel reload failure"
                    );
                    recovered = true;
                }
            }

            // If the kernel died during a failed clean-restart fallback OR hot-reloading the
            // restored backup failed, restart the kernel with `restored_path` to recover traffic.
            if !recovered {
                let restart_res = if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    self.try_clean_restart_service_config(restored)
                        .await
                        .map(|_| ())
                } else if let Some(bin_path) = self.resolve_kernel_binary() {
                    let _ = self.stop_supervisor().await;
                    self.remove_stale_unix_socket();
                    match self
                        .supervisor
                        .start(&bin_path, &runtime_dir, restored)
                        .await
                    {
                        Ok(pid) => match self.wait_for_control_plane().await {
                            Ok(_) => {
                                let kernel_version =
                                    self.kernel.fetch_version().await.ok().flatten();
                                let started_at = now_unix_secs();
                                self.snapshots.publish_runtime(|runtime| {
                                    runtime.kernel_running = true;
                                    runtime.kernel_pid = Some(pid);
                                    runtime.kernel_version = kernel_version;
                                    runtime.kernel_started_at_unix_secs = Some(started_at);
                                });
                                self.telemetry.reconnect_all();
                                Ok(())
                            }
                            Err(err) => {
                                let _ = self.stop_supervisor().await;
                                Err(err)
                            }
                        },
                        Err(err) => Err(CoreError::Kernel(err)),
                    }
                } else {
                    Err(CoreError::KernelBinaryNotFound)
                };

                match restart_res {
                    Ok(()) => {
                        tracing::warn!(
                            error = %original_err,
                            "restarted kernel with restored last_known_good.yaml after reload/restart failure"
                        );
                        recovered = true;
                    }
                    Err(rb_restart_err) => {
                        tracing::error!(
                            original_error = %original_err,
                            rollback_error = %rb_restart_err,
                            "failed to recover kernel with restored last_known_good.yaml"
                        );
                    }
                }
            }
        }

        // If recovery failed and the kernel is no longer running, immediately disable OS System
        // Proxy and publish dead runtime state so user internet is never blackholed.
        if !recovered && !self.supervisor.refresh_running().await.unwrap_or(false) {
            self.clear_tun_start_verification();
            self.kernel_expected_running = false;
            self.disable_os_sysproxy_best_effort("reload_rollback_failed")
                .await;
            self.remove_stale_unix_socket();
            self.clear_proxies_slice();
            self.clear_live_telemetry_rates();
            let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_running = false;
                runtime.kernel_pid = None;
                runtime.kernel_version = None;
                runtime.kernel_started_at_unix_secs = None;
                runtime.system_proxy_enabled = false;
                runtime.tun_enabled = false;
                runtime.running_previous_revision = None;
                if is_service && matches!(runtime.service_status, ServiceStatus::Available { .. }) {
                    runtime.service_status = ServiceStatus::Available { running_pid: None };
                }
            });
        } else {
            self.set_running_previous_revision(original_err.to_string());
        }
    }

    pub(super) async fn handle_shutdown(&mut self) -> Result<(), CoreError> {
        if self.shutdown_completed {
            if let Some(ref bus) = self.os_events {
                bus.notify_session_end_complete();
            }
            return Ok(());
        }
        self.shutdown_completed = true;

        let was_tun_active = self.snapshots.snapshot().runtime.tun_enabled;
        self.shutdown_token.cancel();
        self.cancel_boot_service_retry(true);
        self.pending_network_boot_retry = false;
        self.mark_initial_bootstrap_settled("shutdown");
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.watchdog_consecutive_ipc_failures = 0;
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
        self.remove_stale_unix_socket();
        self.clear_proxies_slice();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
            runtime.tun_enabled = false;
            runtime.running_previous_revision = None;
        });

        if was_tun_active {
            flush_dns_cache_best_effort("shutdown").await;
        }
        if let Some(ref bus) = self.os_events {
            bus.notify_session_end_complete();
        }
        stop_res
    }

    /// Urgent OS session-ending cleanup (Windows `WM_QUERYENDSESSION` / `WM_ENDSESSION`):
    /// disables OS System Proxy immediately and stops the kernel within a hard 2-second deadline.
    pub(super) async fn handle_session_ending(&mut self) -> Result<(), CoreError> {
        if self.shutdown_completed {
            if let Some(ref bus) = self.os_events {
                bus.notify_session_end_complete();
            }
            return Ok(());
        }
        self.shutdown_completed = true;

        let deadline = tokio::time::Instant::now() + SESSION_ENDING_HARD_DEADLINE;
        self.shutdown_token.cancel();
        self.cancel_boot_service_retry(true);
        self.pending_network_boot_retry = false;
        self.mark_initial_bootstrap_settled("session_ending");
        let usage_flush = self.usage.take().map(super::usage::Recorder::begin_stop);
        self.clear_tun_start_verification();
        self.kernel_expected_running = false;
        self.watchdog_consecutive_ipc_failures = 0;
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

        self.remove_stale_unix_socket();
        self.clear_proxies_slice();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
            runtime.tun_enabled = false;
            runtime.running_previous_revision = None;
        });
        if let Some(flush) = usage_flush
            && !matches!(
                tokio::time::timeout_at(deadline, flush).await,
                Ok(Ok(Ok(())))
            )
        {
            tracing::warn!("session ended before final usage write completed");
        }
        if let Some(ref bus) = self.os_events {
            bus.notify_session_end_complete();
        }
        stop_res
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
    pub(super) fn clear_tun_start_verification(&mut self) {
        self.tun_start_verify = None;
        self.set_tun_verifying(false);
    }

    /// Returns the next scheduled poll instant when a TUN startup grace window is active.
    pub(super) fn tun_start_verify_next_poll(&self) -> Option<tokio::time::Instant> {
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
    pub(super) async fn begin_tun_start_verification(&mut self) {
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
    pub(super) async fn poll_tun_start_verify(&mut self) {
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
    pub(super) async fn verify_live_tun_state_readback(&mut self) {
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
    pub(super) async fn confirm_tun_enabled_blocking(&mut self) -> Option<TunUnavailableReason> {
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
    pub(super) fn tun_unavailable_reason(&self) -> TunUnavailableReason {
        let privileged = matches!(self.supervisor, KernelSupervisor::Service(_))
            || verve_sys::is_process_elevated();
        if privileged {
            TunUnavailableReason::DeviceCreationFailed
        } else {
            TunUnavailableReason::InsufficientPrivileges
        }
    }

    pub(super) async fn wait_for_control_plane(&mut self) -> Result<ProxyTopology, CoreError> {
        let deadline = tokio::time::Instant::now() + self.config.startup_timeout;
        let empty_topology_grace = Duration::from_millis(1500).min(self.config.startup_timeout / 2);
        let mut empty_topology_since: Option<tokio::time::Instant> = None;
        let mut backoff = Duration::from_millis(25);

        loop {
            match self.supervisor.refresh_running().await {
                Ok(false) => {
                    let stderr = self.supervisor.refresh_stderr_tail(10).await;
                    let detail = if stderr.is_empty() {
                        "kernel process exited unexpectedly during startup".to_owned()
                    } else {
                        format!(
                            "kernel process exited during startup: {}",
                            stderr.join(" | ")
                        )
                    };
                    return Err(CoreError::Kernel(KernelError::Protocol(detail)));
                }
                Ok(true) => {}
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "failed to query supervisor liveness during startup"
                    );
                    if !self.supervisor.is_running() {
                        let stderr = self.supervisor.stderr_tail(10);
                        let detail = if stderr.is_empty() {
                            "kernel process exited unexpectedly during startup".to_owned()
                        } else {
                            format!(
                                "kernel process exited during startup: {}",
                                stderr.join(" | ")
                            )
                        };
                        return Err(CoreError::Kernel(KernelError::Protocol(detail)));
                    }
                }
            }

            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(CoreError::Kernel(KernelError::Timeout));
            }
            let remaining = deadline - now;

            match tokio::time::timeout(remaining, self.kernel.fetch_proxies()).await {
                Ok(Ok(topology)) => {
                    if !topology.groups.is_empty() || !topology.nodes.is_empty() {
                        return Ok(topology);
                    }
                    let now_ok = tokio::time::Instant::now();
                    let first_empty = *empty_topology_since.get_or_insert(now_ok);
                    if now_ok.saturating_duration_since(first_empty) >= empty_topology_grace
                        || now_ok >= deadline
                    {
                        return Ok(topology);
                    }
                    tracing::debug!(
                        "kernel control plane returned empty /proxies during startup; waiting briefly for topology"
                    );
                }
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "kernel control plane not ready yet");
                }
                Err(_) => {
                    return Err(CoreError::Kernel(KernelError::Timeout));
                }
            }

            let now_after = tokio::time::Instant::now();
            if now_after >= deadline {
                return Err(CoreError::Kernel(KernelError::Timeout));
            }
            let sleep_for = backoff.min(deadline - now_after);
            tokio::time::sleep(sleep_for).await;
            backoff = (backoff * 2).min(Duration::from_millis(150));
        }
    }

    pub(super) fn sync_supervisor_kind(&mut self, service_mode_enabled: bool) {
        if self.supervisor.is_running() {
            return;
        }
        let want_service = service_mode_enabled && self.config.service_ipc_client.is_some();
        let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));
        if want_service == is_service {
            return;
        }

        self.supervisor = if want_service && let Some(ref client) = self.config.service_ipc_client {
            KernelSupervisor::Service(DaemonIpcSupervisor::new(
                Arc::clone(client),
                "mihomo",
                self.config.control_endpoint.as_str_lossy().into_owned(),
            ))
        } else {
            KernelSupervisor::Direct(DirectProcessSupervisor::new())
        };
    }

    pub(super) fn resolve_kernel_binary_resolution(&self) -> MihomoBinaryResolution {
        resolve_kernel_binary_resolution_for(&self.local, self.config.kernel_binary_path.as_deref())
    }

    pub(super) fn resolve_kernel_binary(&self) -> Option<PathBuf> {
        self.resolve_kernel_binary_resolution().into_path()
    }

    pub(super) fn notify_binary_path_updated(&self, path: &std::path::Path) {
        if let Some(ref updater) = self.config.binary_path_updater {
            updater(path.to_path_buf());
        }
    }

    pub(super) async fn stop_supervisor(&mut self) -> Result<(), CoreError> {
        match &self.supervisor {
            KernelSupervisor::Direct(_) => Ok(self.supervisor.stop().await?),
            KernelSupervisor::Service(_) if self.supervisor.is_running() => {
                match self.supervisor.stop().await {
                    Ok(()) | Err(KernelError::NotRunning) => Ok(()),
                    Err(err) => Err(err.into()),
                }
            }
            KernelSupervisor::Service(_) => Ok(()),
        }
    }

    /// Resets transient live throughput/memory readouts when the kernel stops so Overview does
    /// not freeze on stale non-zero speeds, while preserving cumulative totals and chart history.
    pub(super) fn clear_live_telemetry_rates(&self) {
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

    pub(super) fn remove_stale_unix_socket(&self) {
        #[cfg(unix)]
        if let verve_kernel::ControlEndpoint::UnixSocket(ref path) = self.config.control_endpoint {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(super) async fn apply_proxy_target(
        &mut self,
        pac: Option<verve_config::PacUrl>,
    ) -> Result<(), CoreError> {
        let bypass = self.effective_bypass_list();
        let port = self.syncable.mixed_port;
        let manager = self.sysproxy_manager.clone();
        tokio::task::spawn_blocking(move || match pac {
            Some(url) => manager.enable_pac(url.as_str()),
            None => manager.enable("127.0.0.1", port, &bypass),
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
        .map_err(CoreError::from)
    }

    /// Runs WinINET / OS system proxy enable on a blocking thread so `run_loop` never stalls.
    ///
    /// On failure the live OS proxy is read back and published so the switch reflects reality.
    pub(super) async fn apply_os_sysproxy_enabled(&mut self) -> Result<(), CoreError> {
        let res = self
            .apply_proxy_target(self.local.system_proxy_pac_url.clone())
            .await;
        if let Err(err) = res {
            if let Some(live) = self.read_os_sysproxy_routes_to_verve().await {
                self.publish_sysproxy_truth(live);
            }
            return Err(err);
        }
        self.sysproxy_applied = true;
        self.last_sysproxy_guard_check = Instant::now();
        self.snapshots.publish_runtime(|runtime| {
            runtime.system_proxy_enabled = true;
            runtime.clear_sysproxy_fault();
        });
        Ok(())
    }

    /// Runs WinINET / OS system proxy disable on a blocking thread so `run_loop` never stalls.
    pub(super) async fn disable_os_sysproxy(&mut self) -> Result<(), CoreError> {
        let manager = self.sysproxy_manager.clone();
        tokio::task::spawn_blocking(move || manager.disable())
            .await
            .map_err(|_| CoreError::ChannelClosed)??;
        self.sysproxy_applied = false;
        self.snapshots.publish_runtime(|runtime| {
            runtime.system_proxy_enabled = false;
            runtime.clear_sysproxy_fault();
        });
        Ok(())
    }

    /// Best-effort OS system proxy disable without propagating errors (used during stop/crash/shutdown).
    pub(super) async fn disable_os_sysproxy_best_effort(&mut self, reason: &'static str) {
        if !self.sysproxy_applied && !self.sysproxy_manager.marker_path().exists() {
            return;
        }
        let manager = self.sysproxy_manager.clone();
        match tokio::task::spawn_blocking(move || manager.disable()).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    reason,
                    error = %err,
                    "failed to restore OS system proxy"
                );
            }
            Err(err) => {
                tracing::warn!(
                    reason,
                    error = %err,
                    "blocking worker failed while restoring OS system proxy"
                );
            }
        }
        self.sysproxy_applied = false;
    }
}

/// Best-effort host DNS resolver cache flush executed on a blocking thread after TUN changes/stop.
pub(super) async fn flush_dns_cache_best_effort(reason: &'static str) {
    let _ = tokio::task::spawn_blocking(move || {
        if let Err(err) = verve_sys::flush_dns_cache() {
            tracing::debug!(reason, error = %err, "best-effort OS DNS cache flush failed");
        }
    })
    .await;
}

fn parse_control_endpoint(raw: &str) -> ControlEndpoint {
    #[cfg(windows)]
    {
        ControlEndpoint::NamedPipe(raw.to_owned())
    }
    #[cfg(not(windows))]
    {
        if raw.starts_with(r"\\.\pipe\") {
            ControlEndpoint::NamedPipe(raw.to_owned())
        } else {
            ControlEndpoint::UnixSocket(PathBuf::from(raw))
        }
    }
}

/// Resolves the effective Mihomo binary path and source tier for `local` + optional explicit
/// coordinator override.
pub(super) fn resolve_kernel_binary_resolution_for(
    local: &LocalMachineConfig,
    explicit_override: Option<&Path>,
) -> MihomoBinaryResolution {
    if let Some(ref local_bin) = local.mihomo_binary_path
        && local_bin.is_file()
    {
        return MihomoBinaryResolution::Custom(local_bin.clone());
    }
    if let Some(explicit) = explicit_override
        && explicit.is_file()
    {
        return MihomoBinaryResolution::Custom(explicit.to_path_buf());
    }
    resolve_mihomo_binary(local.mihomo_binary_path.as_deref())
}

/// Windows Winsock `WSAEACCES` (`10013`) raw OS error code.
const WSAEACCES_RAW_ERROR: i32 = 10013;

/// Probes whether `addr` can be bound on TCP without calling `listen()`.
///
/// On Windows, `std::net::TcpListener::bind` invokes both `bind()` and `listen()`. Calling
/// `listen()` on wildcard or LAN addresses (`0.0.0.0`, `[::]`) triggers a Windows Defender
/// Firewall inbound-access prompt for both `verve-app.exe` and rebuilt test binaries. Calling
/// `bind()` alone on a TCP stream socket validates port conflicts (`WSAEADDRINUSE` / `WSAEACCES`)
/// and Windows Hyper-V / WinNAT excluded port ranges without entering the `LISTEN` state or
/// triggering firewall prompts.
///
/// For wildcard targets (`0.0.0.0` / `[::]`), the matching loopback target is also probed so
/// platforms that allow binding a wildcard alongside an existing loopback listener (Windows
/// without `SO_EXCLUSIVEADDRUSE`, and macOS/BSD with `SO_REUSEADDR`) still detect loopback
/// conflicts without colliding with unrelated outbound ephemeral sockets. On Windows, IPv4
/// loopback/wildcard probes also consult the passive OS TCP table (`GetExtendedTcpTable`) so
/// active listeners on overlapping addresses (such as a `0.0.0.0` or LAN-interface listener)
/// are always caught.
pub(crate) fn probe_tcp_port_bindable(addr: SocketAddr) -> std::io::Result<()> {
    probe_single_tcp_socket_bindable(addr)?;

    if addr.ip().is_unspecified() {
        let loopback = match addr {
            SocketAddr::V4(v4) => SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, v4.port())),
            SocketAddr::V6(v6) => SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, v6.port())),
        };
        probe_single_tcp_socket_bindable(loopback)?;
    }

    #[cfg(windows)]
    if let SocketAddr::V4(v4) = addr
        && (v4.ip().is_unspecified() || v4.ip().is_loopback())
        && let Ok(Some(usage)) =
            verve_sys::inspect_tcp_port_usage(v4.port(), v4.ip().is_unspecified())
        && usage.has_listener
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "port is already in use by an active TCP listener",
        ));
    }

    Ok(())
}

fn probe_single_tcp_socket_bindable(addr: SocketAddr) -> std::io::Result<()> {
    let domain = match addr {
        SocketAddr::V4(_) => socket2::Domain::IPV4,
        SocketAddr::V6(_) => socket2::Domain::IPV6,
    };
    let socket = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    // Match `std::net::TcpListener::bind` on Unix so lingering `TIME_WAIT` sockets do not cause
    // false `EADDRINUSE` rejections. Never set `SO_REUSEADDR` on Windows where it permits
    // hijacking an already-bound listener port.
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.bind(&addr.into())
}

/// Checks whether `mixed_port` is currently bindable on TCP before starting the kernel or
/// switching ports, surfacing actionable port-conflict / Windows Hyper-V reservation errors.
///
/// In privileged service mode on Windows, `verve-app` runs unelevated while `mihomo` runs under
/// `verve-service` (`NT AUTHORITY\SYSTEM`). Immediately after stopping `mihomo`, lingering
/// `SYSTEM`-owned `TIME_WAIT` / `FIN_WAIT_2` connections on `mixed_port` cause unelevated
/// `bind` probes to fail with `WSAEACCES (10013)` even though `verve-service` can
/// bind the port immediately in its own security context. When `service_mode` is `true` and
/// `bind` returns `WSAEACCES`, we inspect the live OS TCP table to distinguish real conflicts
/// (active `LISTEN` sockets or Windows excluded port ranges) from harmless residual closing
/// connections.
pub(super) async fn precheck_mixed_port_available(
    port: u16,
    allow_lan: bool,
    ipv6: bool,
    service_mode: bool,
) -> Result<(), CoreError> {
    tokio::task::spawn_blocking(move || {
        precheck_mixed_port_sync_with_v6(
            port,
            allow_lan,
            ipv6,
            service_mode,
            probe_tcp_port_bindable,
            verve_sys::inspect_tcp_port_usage,
        )
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

/// Probes only the IPv6 bind target (`[::1]` or `[::]`) for `mixed_port` when `ipv6` flips
/// `false -> true` on an unchanged running port so an active IPv4 listener does not trip the probe.
pub(super) async fn precheck_mixed_port_ipv6_only(
    port: u16,
    allow_lan: bool,
    service_mode: bool,
) -> Result<(), CoreError> {
    tokio::task::spawn_blocking(move || {
        if port == 0 {
            return Err(CoreError::InvalidInput(
                "mixed_port must be greater than 0".into(),
            ));
        }
        let v6_addr: SocketAddr = if allow_lan {
            SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port))
        } else {
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))
        };
        precheck_ipv6_addr_sync(
            v6_addr,
            allow_lan,
            service_mode,
            probe_tcp_port_bindable,
            verve_sys::inspect_tcp_port_usage,
        )
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

/// Checks whether an `external-controller` TCP `listen_addr` (e.g. `127.0.0.1:9090` or
/// `[::1]:9090`) is currently bindable before starting/restarting Mihomo.
pub(super) async fn precheck_external_controller_available(
    listen_addr: &str,
    service_mode: bool,
) -> Result<(), CoreError> {
    let trimmed = listen_addr.trim();
    let Ok(addr) = trimmed.parse::<SocketAddr>() else {
        // Non-IP hostname forms (e.g. `localhost:9090`): resolve or skip silently if unparsable
        // (schema validation already enforces syntax).
        if let Some((host, port_str)) = trimmed.rsplit_once(':')
            && host.eq_ignore_ascii_case("localhost")
            && let Ok(port) = port_str.parse::<u16>()
            && port > 0
        {
            let loopback = SocketAddr::from(([127, 0, 0, 1], port));
            return tokio::task::spawn_blocking(move || {
                precheck_single_addr_sync(
                    loopback,
                    false,
                    service_mode,
                    probe_tcp_port_bindable,
                    verve_sys::inspect_tcp_port_usage,
                )
            })
            .await
            .map_err(|_| CoreError::ChannelClosed)?;
        }
        return Ok(());
    };
    let allow_lan = !addr.ip().is_loopback();
    tokio::task::spawn_blocking(move || {
        if addr.is_ipv6() {
            precheck_ipv6_addr_sync(
                addr,
                allow_lan,
                service_mode,
                probe_tcp_port_bindable,
                verve_sys::inspect_tcp_port_usage,
            )
        } else {
            precheck_single_addr_sync(
                addr,
                allow_lan,
                service_mode,
                probe_tcp_port_bindable,
                verve_sys::inspect_tcp_port_usage,
            )
        }
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

#[cfg(test)]
fn precheck_mixed_port_sync_with<FBind, FInspect>(
    port: u16,
    allow_lan: bool,
    service_mode: bool,
    try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnMut(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    precheck_mixed_port_sync_with_v6(port, allow_lan, false, service_mode, try_bind, inspect_tcp)
}

fn precheck_mixed_port_sync_with_v6<FBind, FInspect>(
    port: u16,
    allow_lan: bool,
    ipv6: bool,
    service_mode: bool,
    mut try_bind: FBind,
    mut inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnMut(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    if port == 0 {
        return Err(CoreError::InvalidInput(
            "mixed_port must be greater than 0".into(),
        ));
    }
    let addr: std::net::SocketAddr = if allow_lan {
        std::net::SocketAddr::from(([0, 0, 0, 0], port))
    } else {
        std::net::SocketAddr::from(([127, 0, 0, 1], port))
    };

    precheck_single_addr_sync(
        addr,
        allow_lan,
        service_mode,
        &mut try_bind,
        &mut inspect_tcp,
    )?;

    if ipv6 {
        let v6_addr: std::net::SocketAddr = if allow_lan {
            std::net::SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, port))
        } else {
            std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))
        };
        precheck_ipv6_addr_sync(
            v6_addr,
            allow_lan,
            service_mode,
            &mut try_bind,
            &mut inspect_tcp,
        )?;
    }

    Ok(())
}

fn is_ipv6_stack_unavailable(err: &std::io::Error) -> bool {
    // Windows WSAEAFNOSUPPORT (10047), WSAEADDRNOTAVAIL (10049); Unix EAFNOSUPPORT / EADDRNOTAVAIL.
    matches!(
        err.kind(),
        std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
    ) || matches!(err.raw_os_error(), Some(10047 | 10049 | 97 | 47))
}

fn precheck_ipv6_addr_sync<FBind, FInspect>(
    addr: std::net::SocketAddr,
    allow_lan: bool,
    service_mode: bool,
    mut try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnOnce(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    let err = match try_bind(addr) {
        Ok(()) => return Ok(()),
        Err(err) if is_ipv6_stack_unavailable(&err) => {
            tracing::debug!(%addr, error = %err, "IPv6 unavailable on host; skipping IPv6 port precheck");
            return Ok(());
        }
        Err(err) => err,
    };

    handle_precheck_bind_error(addr, allow_lan, service_mode, err, try_bind, inspect_tcp)
}

fn precheck_single_addr_sync<FBind, FInspect>(
    addr: std::net::SocketAddr,
    allow_lan: bool,
    service_mode: bool,
    mut try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnOnce(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    let err = match try_bind(addr) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    handle_precheck_bind_error(addr, allow_lan, service_mode, err, try_bind, inspect_tcp)
}

fn handle_precheck_bind_error<FBind, FInspect>(
    addr: std::net::SocketAddr,
    allow_lan: bool,
    service_mode: bool,
    err: std::io::Error,
    mut try_bind: FBind,
    inspect_tcp: FInspect,
) -> Result<(), CoreError>
where
    FBind: FnMut(std::net::SocketAddr) -> std::io::Result<()>,
    FInspect: FnOnce(u16, bool) -> Result<Option<verve_sys::TcpPortUsage>, verve_sys::SysError>,
{
    let port = addr.port();
    if service_mode && err.raw_os_error() == Some(WSAEACCES_RAW_ERROR) {
        match inspect_tcp(port, allow_lan) {
            Ok(Some(usage)) if !usage.has_listener && usage.residual_closing_count > 0 => {
                tracing::info!(
                    port,
                    %addr,
                    residual_closing_count = usage.residual_closing_count,
                    "ignoring cross-context WSAEACCES during service-mode port precheck: no active TCP listener, only residual closing connections"
                );
                return Ok(());
            }
            Ok(Some(usage)) if !usage.has_listener => {
                // The last residual TIME_WAIT / FIN_WAIT_2 socket may have drained between the
                // initial bind probe and inspecting the TCP table; retry once to rule out a
                // transient race before rejecting as a reserved/excluded port range.
                if try_bind(addr).is_ok() {
                    return Ok(());
                }
            }
            Ok(Some(_)) => {
                // Active TCP listener detected on a conflicting address/port: genuine conflict.
            }
            Ok(None) => {}
            Err(inspect_err) => {
                tracing::warn!(
                    port,
                    %addr,
                    error = %inspect_err,
                    "failed to inspect OS TCP table after service-mode WSAEACCES"
                );
            }
        }
    }

    Err(CoreError::PortInUse {
        port,
        detail: format!("({addr}): {err}"),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io;

    use verve_sys::{SysError, TcpPortUsage};

    use super::*;

    #[test]
    fn precheck_rejects_zero_port_without_probing() {
        let called = Cell::new(false);
        let err = precheck_mixed_port_sync_with(
            0,
            false,
            true,
            |_| {
                called.set(true);
                Ok(())
            },
            |_, _| {
                called.set(true);
                Ok(None)
            },
        )
        .expect_err("port 0 must fail");
        assert!(matches!(err, CoreError::InvalidInput(_)));
        assert!(!called.get());
    }

    #[test]
    fn precheck_service_mode_allows_cross_context_wsaeacces_with_only_residual_closing_sockets() {
        let res = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |port, allow_lan| {
                assert_eq!(port, 7897);
                assert!(!allow_lan);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 5,
                }))
            },
        );
        assert!(
            res.is_ok(),
            "residual closing sockets should not block service-mode start: {res:?}"
        );
    }

    #[test]
    fn precheck_service_mode_still_rejects_wsaeacces_when_active_listener_exists() {
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: true,
                    residual_closing_count: 5,
                }))
            },
        )
        .expect_err("active listener must still fail precheck");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
    }

    #[test]
    fn precheck_service_mode_still_rejects_excluded_port_range_with_no_tcp_entries() {
        let bind_attempts = Cell::new(0usize);
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| {
                bind_attempts.set(bind_attempts.get() + 1);
                Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR))
            },
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 0,
                }))
            },
        )
        .expect_err("persistent WSAEACCES with no TCP entries must fail as excluded/blocked port");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
        assert_eq!(
            bind_attempts.get(),
            2,
            "must retry once to rule out draining race"
        );
    }

    #[test]
    fn precheck_service_mode_succeeds_when_retry_binds_after_last_closing_socket_drains() {
        let bind_attempts = Cell::new(0usize);
        let res = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| {
                let attempt = bind_attempts.get() + 1;
                bind_attempts.set(attempt);
                if attempt == 1 {
                    Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR))
                } else {
                    Ok(())
                }
            },
            |_, _| {
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 0,
                }))
            },
        );
        assert!(res.is_ok());
        assert_eq!(bind_attempts.get(), 2);
    }

    #[test]
    fn precheck_user_mode_rejects_wsaeacces_without_bypassing() {
        let inspected = Cell::new(false);
        let err = precheck_mixed_port_sync_with(
            7897,
            false,
            false,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| {
                inspected.set(true);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 2,
                }))
            },
        )
        .expect_err("user mode must reject WSAEACCES because mihomo runs in the same user context");
        assert!(matches!(err, CoreError::PortInUse { port: 7897, .. }));
        assert!(!inspected.get());
    }

    #[test]
    fn precheck_service_mode_rejects_non_wsaeacces_and_inspection_errors() {
        let inspected = Cell::new(false);
        let addr_in_use_err = precheck_mixed_port_sync_with(
            7897,
            true,
            true,
            |_| Err(io::Error::from_raw_os_error(10048)),
            |_, _| {
                inspected.set(true);
                Ok(Some(TcpPortUsage {
                    has_listener: false,
                    residual_closing_count: 1,
                }))
            },
        )
        .expect_err("WSAEADDRINUSE must fail immediately");
        assert!(matches!(
            addr_in_use_err,
            CoreError::PortInUse { port: 7897, .. }
        ));
        assert!(!inspected.get());

        let inspect_err = precheck_mixed_port_sync_with(
            7897,
            false,
            true,
            |_| Err(io::Error::from_raw_os_error(WSAEACCES_RAW_ERROR)),
            |_, _| Err(SysError::Io(io::Error::other("table unavailable"))),
        )
        .expect_err("TCP table inspection failure must fail closed");
        assert!(matches!(
            inspect_err,
            CoreError::PortInUse { port: 7897, .. }
        ));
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

    fn pick_free_wildcard_v4_port() -> u16 {
        use std::net::Ipv4Addr;

        // Bind `0.0.0.0:0` (without `listen()`) so the OS chooses an available IPv4 port.
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .expect("create ephemeral probe socket");
        sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())
            .expect("bind ephemeral wildcard port");
        sock.local_addr()
            .expect("read ephemeral local addr")
            .as_socket()
            .expect("IPv4 socket addr")
            .port()
    }

    #[test]
    fn probe_tcp_port_bindable_detects_loopback_and_wildcard_conflicts_without_listening() {
        use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

        let free_port = pick_free_wildcard_v4_port();
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, free_port)))
            .expect("free loopback port should be bindable");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, free_port)))
            .expect("free wildcard v4 port should be bindable");

        // An active loopback listener must cause both loopback and wildcard IPv4 probes to fail
        // without ever calling `listen()`.
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind occupied loopback");
        let port = occupied.local_addr().unwrap().port();
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .expect_err("loopback probe must detect occupied loopback port");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .expect_err("wildcard probe must detect occupied loopback port");

        // IPv6 probes set `only_v6(true)`, so an IPv4-only listener on `port` must not block an
        // IPv6 probe unless IPv6 itself is unavailable on this host.
        if let Err(err) = probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
            assert!(
                is_ipv6_stack_unavailable(&err),
                "unexpected IPv6 probe failure while only IPv4 loopback is bound: {err}"
            );
        }

        // When IPv6 loopback is available, an active `[::1]` listener must fail both `[::1]` and
        // `[::]` probes without calling `listen()`.
        if let Ok(v6_occupied) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            let v6_port = v6_occupied.local_addr().unwrap().port();
            probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::LOCALHOST, v6_port)))
                .expect_err("IPv6 loopback probe must detect occupied [::1] port");
            probe_tcp_port_bindable(SocketAddr::from((Ipv6Addr::UNSPECIFIED, v6_port)))
                .expect_err("IPv6 wildcard probe must detect occupied [::1] port");
        }
    }

    #[test]
    fn probe_tcp_port_bindable_allows_same_user_time_wait_socket() {
        use std::io::Read as _;
        use std::net::{Ipv4Addr, TcpListener, TcpStream};

        let port = pick_free_wildcard_v4_port();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).expect("bind loopback");
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect loopback");
        let (server_conn, _) = listener.accept().expect("accept loopback");
        // Closing the server end first leaves the listening port in `TIME_WAIT`.
        drop(server_conn);
        drop(listener);
        let mut buf = [0u8; 16];
        let _ = client.read(&mut buf);
        drop(client);

        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .expect("same-user TIME_WAIT must not block loopback precheck");
        probe_tcp_port_bindable(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .expect("same-user TIME_WAIT must not block wildcard precheck");
    }
}
