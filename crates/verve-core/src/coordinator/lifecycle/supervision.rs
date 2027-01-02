//! Supervisor selection, service metadata, executable resolution and control-plane readiness.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use verve_config::LocalMachineConfig;
use verve_kernel::{
    DaemonIpcSupervisor, DirectProcessSupervisor, KernelError, KernelSupervisor, ProxyKernel,
    ProxyTopology,
};
use verve_kernel_mihomo::{MihomoBinaryResolution, resolve_mihomo_binary};

use crate::coordinator::network::probe_service_status_detailed;
use crate::coordinator::{AppCoordinator, InternalEvent};
use crate::error::CoreError;

fn startup_exit_error(stderr: &[String]) -> CoreError {
    let detail = if stderr.is_empty() {
        "kernel process exited unexpectedly during startup".to_owned()
    } else {
        format!(
            "kernel process exited during startup: {}",
            stderr.join(" | ")
        )
    };
    CoreError::Kernel(KernelError::Protocol(detail))
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Returns the expected Mihomo controller Bearer secret derived from current `syncable` settings.
    pub(in crate::coordinator) fn expected_controller_secret(&self) -> Option<String> {
        (self.syncable.external_controller.enabled
            && !self.syncable.external_controller.secret.is_empty())
        .then(|| self.syncable.external_controller.secret.clone())
    }

    /// Advances the monotonic service-probe epoch so in-flight `ServiceProbe` / `CheckStatus`
    /// results captured prior to this lifecycle transition are ignored upon arrival.
    pub(in crate::coordinator) fn bump_service_probe_epoch(&mut self) -> u64 {
        self.service_probe_epoch = self.service_probe_epoch.wrapping_add(1);
        self.service_probe_epoch
    }

    /// Spawns a background probe of `verve-service` metadata and publishes the result to `RuntimeSlice`.
    pub(in crate::coordinator) fn spawn_service_probe(&self) {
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

    pub(super) async fn wait_for_control_plane(&mut self) -> Result<ProxyTopology, CoreError> {
        let deadline = tokio::time::Instant::now() + self.config.startup_timeout;
        let empty_topology_grace = Duration::from_millis(1500).min(self.config.startup_timeout / 2);
        let mut empty_topology_since: Option<tokio::time::Instant> = None;
        let mut backoff = Duration::from_millis(25);

        loop {
            match self.supervisor.refresh_running().await {
                Ok(false) => {
                    let stderr = self.supervisor.refresh_stderr_tail(10).await;
                    return Err(startup_exit_error(&stderr));
                }
                Ok(true) => {}
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "failed to query supervisor liveness during startup"
                    );
                    if !self.supervisor.is_running() {
                        let stderr = self.supervisor.stderr_tail(10);
                        return Err(startup_exit_error(&stderr));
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

    pub(in crate::coordinator) fn sync_supervisor_kind(&mut self, service_mode_enabled: bool) {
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

    pub(in crate::coordinator) fn resolve_kernel_binary_resolution(
        &self,
    ) -> MihomoBinaryResolution {
        resolve_kernel_binary_resolution_for(&self.local, self.config.kernel_binary_path.as_deref())
    }

    pub(in crate::coordinator) fn resolve_kernel_binary(&self) -> Option<PathBuf> {
        self.resolve_kernel_binary_resolution().into_path()
    }

    pub(in crate::coordinator) fn notify_binary_path_updated(&self, path: &std::path::Path) {
        if let Some(ref updater) = self.config.binary_path_updater {
            updater(path.to_path_buf());
        }
    }

    pub(in crate::coordinator) async fn stop_supervisor(&mut self) -> Result<(), CoreError> {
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

    pub(in crate::coordinator) fn remove_stale_unix_socket(&self) {
        #[cfg(unix)]
        if let verve_kernel::ControlEndpoint::UnixSocket(ref path) = self.config.control_endpoint {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Resolves the effective Mihomo binary path and source tier for `local` + optional explicit
/// coordinator override.
pub(in crate::coordinator) fn resolve_kernel_binary_resolution_for(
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
