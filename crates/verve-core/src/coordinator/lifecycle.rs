//! Kernel process lifecycle, transactional reload/rollback, crash watchdog, boot sequence, and shutdown.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use verve_compiler::{CommittedConfig, CompilerPipeline};
use verve_config::LocalMachineConfig;
use verve_kernel::{
    DaemonIpcSupervisor, DirectProcessSupervisor, KernelError, KernelSupervisor, ProxyKernel,
    ProxyTopology,
};
use verve_kernel_mihomo::{MihomoBinaryResolution, resolve_mihomo_binary};

use crate::coordinator::network::probe_service_status;
use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Async boot/runtime bootstrap: probes `verve-service` in the background, adopts any
    /// already-running service-supervised kernel, starts the kernel if an active profile is
    /// configured, and applies desired OS system proxy intent once ready.
    pub(super) async fn handle_bootstrap_runtime(&mut self) -> Result<(), CoreError> {
        // Probe privileged service status asynchronously so UI does not stay `Unknown`.
        if let Some(client) = self.config.service_ipc_client.clone() {
            let tx = self.internal_tx.clone();
            tokio::spawn(async move {
                let status = probe_service_status(Some(client)).await;
                let _ = tx.send(InternalEvent::ServiceProbe { status });
            });
        }

        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            let _ = self.supervisor.refresh_running().await;
            if self.reconcile_existing_running_kernel().await?.is_some() {
                return Ok(());
            }
        }

        if self.syncable.active_profile_id.is_some() && !self.supervisor.is_running() {
            self.handle_start_kernel().await?;
        } else if self.supervisor.is_running()
            && self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
        {
            self.apply_os_sysproxy_enabled()?;
        }

        Ok(())
    }

    /// Reconciles live supervisor state against `RuntimeSlice` before attempting a fresh start.
    ///
    /// - If `RuntimeSlice` already reports the kernel running, returns [`KernelError::AlreadyRunning`].
    /// - If the supervisor reports a live PID while `RuntimeSlice` reports stopped (for example an
    ///   already-running `verve-service` kernel after app restart), adopts it if the control plane
    ///   responds or stops the unresponsive orphan so a clean start can proceed.
    async fn reconcile_existing_running_kernel(&mut self) -> Result<Option<u32>, CoreError> {
        let Some(pid) = self.supervisor.pid() else {
            return Ok(None);
        };

        if self.snapshots.snapshot().runtime.kernel_running {
            return Err(CoreError::Kernel(KernelError::AlreadyRunning { pid }));
        }

        if self.kernel.fetch_proxies().await.is_ok() {
            tracing::info!(
                pid,
                "adopted live kernel process whose state was not yet reflected in RuntimeSlice"
            );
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

    async fn publish_kernel_running_and_sync(&mut self, pid: u32) {
        let kernel_version = self.kernel.fetch_version().await.ok().flatten();
        let started_at = now_unix_secs();

        // Publish running state BEFORE non-fatal initial topology refresh so a transient proxy
        // fetch error can never leave an orphaned running kernel invisible to the UI.
        self.kernel_expected_running = true;
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = true;
            runtime.kernel_pid = Some(pid);
            runtime.kernel_version = kernel_version;
            runtime.kernel_started_at_unix_secs =
                runtime.kernel_started_at_unix_secs.or(Some(started_at));
            runtime.control_endpoint = Some(self.config.control_endpoint.clone());
            runtime.last_error = None;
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

        // Re-apply desired OS system proxy intent now that the kernel is ready to accept traffic.
        if self.syncable.system_proxy_enabled
            && !self.sysproxy_applied
            && let Err(err) = self.apply_os_sysproxy_enabled()
        {
            tracing::warn!(
                error = %err,
                "failed to apply desired system proxy after kernel start"
            );
            let msg = err.to_string();
            self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
        }
    }

    pub(super) async fn handle_start_kernel(&mut self) -> Result<u32, CoreError> {
        let _ = self.supervisor.refresh_running().await;
        if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
            return Ok(adopted_pid);
        }

        let local = self.config_manager.load_local()?;
        self.local = local.clone();
        self.sync_supervisor_kind(local.service_mode_enabled);

        if matches!(self.supervisor, KernelSupervisor::Service(_)) {
            let _ = self.supervisor.refresh_running().await;
            if let Some(adopted_pid) = self.reconcile_existing_running_kernel().await? {
                return Ok(adopted_pid);
            }
        }

        let resolution = self.resolve_kernel_binary_resolution();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution.clone();
        });
        let bin_path = resolution
            .into_path()
            .ok_or(CoreError::KernelBinaryNotFound)?;
        self.notify_binary_path_updated(&bin_path);

        // Precheck mixed_port bindability before launching the kernel so port conflicts produce
        // an actionable error immediately instead of failing obscurely inside Mihomo.
        if self.config.precheck_mixed_port {
            precheck_mixed_port_available(self.syncable.mixed_port, self.syncable.allow_lan)
                .await?;
        }

        let active_path = self.config_manager.runtime_dir().join("active.yaml");
        if !active_path.exists() {
            let active_id = self
                .syncable
                .active_profile_id
                .clone()
                .ok_or(CoreError::NoActiveProfile)?;
            self.handle_activate_profile(&active_id).await?;
        }

        if self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty()
        {
            self.kernel
                .set_secret(Some(self.syncable.external_controller.secret.clone()));
        }

        self.remove_stale_unix_socket();

        let runtime_dir = self.config_manager.runtime_dir();
        let pid = self
            .supervisor
            .start(&bin_path, &runtime_dir, &active_path)
            .await?;

        if let Err(err) = self.wait_for_control_plane().await {
            if let Err(stop_err) = self.stop_supervisor().await {
                tracing::warn!(
                    error = %stop_err,
                    "failed to stop kernel after startup control-plane failure"
                );
            }
            let _ = self.supervisor.refresh_running().await;
            self.remove_stale_unix_socket();
            self.kernel_expected_running = false;
            self.snapshots.publish_runtime(|runtime| {
                runtime.kernel_running = false;
                runtime.kernel_pid = None;
                runtime.kernel_version = None;
                runtime.kernel_started_at_unix_secs = None;
                runtime.last_error = Some(err.to_string());
            });
            return Err(err);
        }

        self.publish_kernel_running_and_sync(pid).await;
        Ok(pid)
    }

    pub(super) async fn handle_stop_kernel(&mut self) -> Result<(), CoreError> {
        self.kernel_expected_running = false;
        let _ = self.supervisor.refresh_running().await;
        self.stop_supervisor().await?;
        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
        });
        Ok(())
    }

    pub(super) async fn handle_restart_kernel(&mut self) -> Result<u32, CoreError> {
        let _ = self.supervisor.refresh_running().await;
        if self.supervisor.is_running() {
            self.handle_stop_kernel().await?;
        }
        self.handle_start_kernel().await
    }

    /// Periodic watchdog detecting unexpected kernel crashes/exits.
    ///
    /// Immediately disables/restores OS system proxy if applied so user internet is never
    /// blackholed against a dead local port, while preserving desired `syncable.system_proxy_enabled`.
    pub(super) async fn check_kernel_liveness(&mut self) {
        if !self.kernel_expected_running {
            return;
        }
        match self.supervisor.refresh_running().await {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to query supervisor liveness during crash watchdog tick"
                );
                return;
            }
        }

        self.kernel_expected_running = false;
        let stderr = self.supervisor.refresh_stderr_tail(10).await;
        let crash_msg = if stderr.is_empty() {
            "proxy kernel exited unexpectedly".to_owned()
        } else {
            format!("proxy kernel exited unexpectedly: {}", stderr.join(" | "))
        };
        tracing::error!(detail = %crash_msg, "live kernel crash watchdog triggered");

        if self.sysproxy_applied || self.sysproxy_manager.marker_path().exists() {
            if let Err(err) = self.sysproxy_manager.disable() {
                tracing::error!(
                    error = %err,
                    "failed to restore OS system proxy after unexpected kernel crash"
                );
            }
            self.sysproxy_applied = false;
        }

        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
            runtime.last_error = Some(crash_msg);
        });
    }

    /// Compiles, preflight-validates, commits `active.yaml` (backing up `last_known_good.yaml`),
    /// and if the kernel is running reloads it transactionally — automatically rolling back to
    /// `last_known_good.yaml` if `reload_config` fails.
    pub(super) async fn compile_reload_and_refresh_active(
        &mut self,
        profile_id: &str,
        post_reload_secret: Option<Option<String>>,
    ) -> Result<CommittedConfig, CoreError> {
        let (_profile, committed) = self.compile_and_commit_profile(profile_id).await?;
        if self.supervisor.is_running() {
            self.reload_or_rollback_active(&committed).await?;
            if let Some(secret) = post_reload_secret {
                self.kernel.set_secret(secret);
            }
            self.apply_saved_selections(profile_id).await;
            self.refresh_proxies_internal().await?;
        } else if let Some(secret) = post_reload_secret {
            self.kernel.set_secret(secret);
        }
        Ok(committed)
    }

    /// Calls `kernel.reload_config` on `committed.active_path`; if reload fails and a
    /// `last_known_good.yaml` backup was created, atomically restores it and re-reloads the kernel.
    pub(super) async fn reload_or_rollback_active(
        &mut self,
        committed: &CommittedConfig,
    ) -> Result<(), CoreError> {
        match self.kernel.reload_config(&committed.active_path).await {
            Ok(()) => Ok(()),
            Err(reload_err) => {
                if committed.backup_path.is_some() {
                    let runtime_dir = self.config_manager.runtime_dir();
                    match CompilerPipeline::restore_last_known_good(&runtime_dir).await {
                        Ok(restored_path) => {
                            if let Err(rb_reload_err) =
                                self.kernel.reload_config(&restored_path).await
                            {
                                tracing::error!(
                                    original_error = %reload_err,
                                    rollback_error = %rb_reload_err,
                                    "failed to reload restored last_known_good.yaml after reload failure"
                                );
                            } else {
                                tracing::warn!(
                                    error = %reload_err,
                                    "rolled back active.yaml to last_known_good.yaml after kernel reload failure"
                                );
                            }
                        }
                        Err(rb_err) => {
                            tracing::error!(
                                original_error = %reload_err,
                                rollback_error = %rb_err,
                                "failed to restore last_known_good.yaml after reload failure"
                            );
                        }
                    }
                }
                Err(CoreError::Kernel(reload_err))
            }
        }
    }

    pub(super) async fn handle_shutdown(&mut self) -> Result<(), CoreError> {
        self.shutdown_token.cancel();
        self.kernel_expected_running = false;
        if let Some(ref mgr) = self.hotkey_manager {
            mgr.shutdown();
        }
        self.telemetry.shutdown().await;

        // Cleanly restore/disable OS system proxy WITHOUT overwriting `syncable.system_proxy_enabled`
        // on disk so the user's "keep proxy enabled across reboots" intent is preserved.
        if self.sysproxy_applied || self.sysproxy_manager.marker_path().exists() {
            if let Err(err) = self.sysproxy_manager.disable() {
                tracing::warn!(error = %err, "failed to disable system proxy during shutdown");
            }
            self.sysproxy_applied = false;
        }

        let stop_res = self.stop_supervisor().await;
        self.remove_stale_unix_socket();
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_running = false;
            runtime.kernel_pid = None;
            runtime.kernel_version = None;
            runtime.kernel_started_at_unix_secs = None;
            runtime.system_proxy_enabled = false;
        });
        stop_res
    }

    pub(super) async fn wait_for_control_plane(&mut self) -> Result<ProxyTopology, CoreError> {
        let deadline = tokio::time::Instant::now() + self.config.startup_timeout;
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
                Ok(Ok(topology)) => return Ok(topology),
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

    pub(super) fn remove_stale_unix_socket(&self) {
        #[cfg(unix)]
        if let verve_kernel::ControlEndpoint::UnixSocket(ref path) = self.config.control_endpoint {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(super) fn apply_os_sysproxy_enabled(&mut self) -> Result<(), CoreError> {
        let bypass = self.effective_bypass_list();
        self.sysproxy_manager
            .enable("127.0.0.1", self.syncable.mixed_port, &bypass)?;
        self.sysproxy_applied = true;
        self.last_sysproxy_guard_check = Instant::now();
        self.snapshots.publish_runtime(|runtime| {
            runtime.system_proxy_enabled = true;
            runtime.last_error = None;
        });
        Ok(())
    }

    pub(super) fn disable_os_sysproxy(&mut self) -> Result<(), CoreError> {
        self.sysproxy_manager.disable()?;
        self.sysproxy_applied = false;
        self.snapshots.publish_runtime(|runtime| {
            runtime.system_proxy_enabled = false;
            runtime.last_error = None;
        });
        Ok(())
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

/// Checks whether `mixed_port` is currently bindable on TCP before starting the kernel or
/// switching ports, surfacing actionable port-conflict / Windows Hyper-V reservation errors.
pub(super) async fn precheck_mixed_port_available(
    port: u16,
    allow_lan: bool,
) -> Result<(), CoreError> {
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
    tokio::task::spawn_blocking(move || match TcpListener::bind(addr) {
        Ok(listener) => {
            drop(listener);
            Ok(())
        }
        Err(err) => Err(CoreError::InvalidInput(format!(
            "mixed_port {port} is unavailable or already in use ({addr}): {err}"
        ))),
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}
