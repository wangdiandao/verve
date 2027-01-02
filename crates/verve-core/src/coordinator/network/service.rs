//! Service status, elevated installation and removal commands.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use verve_kernel::{KernelSupervisor, ProxyKernel, ServiceIpcClient};
use verve_sync::sha256_hex;

use super::ServiceReceipt;
use super::probe::{
    is_non_user_writable_install_dir, poll_service_ready, probe_service_status_detailed,
};
use crate::commands::ServiceControlAction;
use crate::coordinator::{AppCoordinator, InternalEvent, ServiceProbeResult, send_reply};
use crate::error::CoreError;
use crate::service_ipc::{ServiceControlBackend, ServiceErrorKind};
use crate::snapshot::{ServiceBusyAction, ServiceStatus};

/// Maximum duration to poll `verve-service` IPC readiness after elevated installation.
const SERVICE_INSTALL_READY_POLL_TIMEOUT: Duration = Duration::from_secs(5);

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Serialize maintenance state here. UAC prompts and readiness polling run off the command loop.
    pub(in crate::coordinator) async fn dispatch_service_action(
        &mut self,
        action: ServiceControlAction,
        reply: Option<oneshot::Sender<Result<ServiceStatus, CoreError>>>,
    ) {
        let ends_maintenance = action != ServiceControlAction::CheckStatus;
        if ends_maintenance && self.service_maintenance.is_some() {
            send_reply(
                "service_action",
                reply,
                Err(CoreError::InvalidInput(
                    "a privileged service install or uninstall is already in progress".into(),
                )),
            );
            return;
        }

        let work = ServiceWork {
            ipc_client: self.config.service_ipc_client.clone(),
            backend: Arc::clone(&self.service_control_backend),
            resolved_bin: self.resolve_kernel_binary(),
            existing_receipt: self.load_service_receipt(),
        };
        let epoch = match action {
            ServiceControlAction::CheckStatus => {
                self.snapshots.publish_runtime(|runtime| {
                    if runtime.service_busy.is_none() {
                        runtime.service_busy = Some(ServiceBusyAction::Checking);
                    }
                });
                self.service_probe_epoch
            }
            ServiceControlAction::Install | ServiceControlAction::InstallAndEnableTun => {
                let epoch = self.bump_service_probe_epoch();
                self.prepare_service_install(action == ServiceControlAction::InstallAndEnableTun);
                epoch
            }
            ServiceControlAction::Uninstall => {
                let epoch = self.bump_service_probe_epoch();
                self.prepare_service_removal().await;
                epoch
            }
        };

        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let outcome = work.run(action).await;
            let _ = tx.send(InternalEvent::ServiceActionCompleted {
                epoch,
                action,
                result: outcome.result,
                probe: Some(outcome.probe),
                installed_receipt: outcome.installed_receipt,
                ends_maintenance,
                reply,
            });
        });
    }

    fn prepare_service_install(&mut self, enable_tun_on_success: bool) {
        self.snapshots.publish_runtime(|runtime| {
            runtime.service_busy = Some(ServiceBusyAction::Installing);
        });
        // Installing or repairing stops the running service (and the kernel it
        // supervises); that drop is expected and the kernel is restarted afterwards.
        // Also auto-start after a successful install/repair when Service Mode is enabled
        // with an active profile and the kernel was blocked by a prior startup/service
        // failure.
        let service_kernel_running =
            self.kernel_expected_running && matches!(self.supervisor, KernelSupervisor::Service(_));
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
    }

    async fn prepare_service_removal(&mut self) {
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
    }
}

struct ServiceWork {
    ipc_client: Option<Arc<dyn ServiceIpcClient>>,
    backend: Arc<dyn ServiceControlBackend>,
    resolved_bin: Option<PathBuf>,
    existing_receipt: Option<ServiceReceipt>,
}

struct ServiceOutcome {
    result: Result<ServiceStatus, CoreError>,
    probe: ServiceProbeResult,
    installed_receipt: Option<ServiceReceipt>,
}

impl ServiceWork {
    async fn run(mut self, action: ServiceControlAction) -> ServiceOutcome {
        let operation = match action {
            ServiceControlAction::CheckStatus => Ok(()),
            ServiceControlAction::Uninstall => {
                let result = self.backend.uninstall_service().await;
                if result.is_ok() {
                    self.existing_receipt = None;
                }
                result
            }
            ServiceControlAction::Install | ServiceControlAction::InstallAndEnableTun => {
                match self.install().await {
                    Ok(receipt) => return self.verify_install(receipt).await,
                    Err(err) => Err(err),
                }
            }
        };

        // A cancelled prompt or failed operation still needs a fresh status with the previous receipt.
        let probe = probe_service_status_detailed(
            self.ipc_client,
            self.resolved_bin,
            self.existing_receipt,
        )
        .await;
        ServiceOutcome {
            result: operation.map(|()| probe.status.clone()),
            probe,
            installed_receipt: None,
        }
    }

    async fn install(&self) -> Result<ServiceReceipt, CoreError> {
        let trusted_dirs = trusted_directories(
            std::env::current_exe().ok().as_deref(),
            self.resolved_bin.as_deref(),
        );
        let mut allowed_sha256 = Vec::new();
        let mut computed_bin_hash = None;
        if let Some(bin) = self.resolved_bin.as_ref().filter(|path| path.is_file()) {
            let pin_binary_digest = !is_non_user_writable_install_dir(bin);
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

        self.backend
            .install_service_with_options(&trusted_dirs, &allowed_sha256)
            .await?;
        Ok(ServiceReceipt {
            service_version: env!("CARGO_PKG_VERSION").to_owned(),
            kernel_path: self
                .resolved_bin
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            kernel_sha256: computed_bin_hash,
            trusted_dirs: trusted_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect(),
        })
    }

    async fn verify_install(self, pending_receipt: ServiceReceipt) -> ServiceOutcome {
        let probe = poll_service_ready(
            self.ipc_client,
            self.resolved_bin,
            Some(pending_receipt.clone()),
            SERVICE_INSTALL_READY_POLL_TIMEOUT,
        )
        .await;
        let result = match &probe.status {
            ServiceStatus::Available { .. } if !probe.needs_repair => Ok(probe.status.clone()),
            _ => {
                let kind = probe.error_kind.unwrap_or(ServiceErrorKind::Unreachable);
                let detail = match &probe.status {
                    ServiceStatus::Unavailable { reason: Some(r) } => r.clone(),
                    _ if probe.needs_repair => {
                        "verve-service is still incompatible after install/repair".to_owned()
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

        ServiceOutcome {
            result,
            probe,
            installed_receipt,
        }
    }
}

// Restrict trust to the app and resolved binary directories. The configuration root may contain user files.
fn trusted_directories(executable: Option<&Path>, binary: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for directory in [executable, binary]
        .into_iter()
        .flatten()
        .filter_map(Path::parent)
    {
        if !paths.iter().any(|path| path == directory) {
            paths.push(directory.to_owned());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::trusted_directories;
    use std::path::{Path, PathBuf};

    #[test]
    fn service_trust_uses_unique_executable_parents_in_order() {
        let app = Some(Path::new("install/verve.exe"));
        let bundled = Some(Path::new("install/mihomo.exe"));
        let custom = Some(Path::new("data/bin/mihomo.exe"));
        assert_eq!(
            trusted_directories(app, bundled),
            [PathBuf::from("install")]
        );
        assert_eq!(
            trusted_directories(app, custom),
            [PathBuf::from("install"), PathBuf::from("data/bin")]
        );
        assert_eq!(
            trusted_directories(None, custom),
            [PathBuf::from("data/bin")]
        );
        assert!(trusted_directories(None, None).is_empty());
    }
}
