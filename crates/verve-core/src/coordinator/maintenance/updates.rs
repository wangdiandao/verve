//! Release checks, download cancellation and installer verification.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::oneshot;
use verve_kernel::ProxyKernel;

use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs, send_reply};
use crate::direct_bypass::discover_direct_bypass_async;
use crate::error::CoreError;
use crate::updater::{UpdateCheckResult, UpdateProgress, UpdateStage};

/// Interval between automatic release checks while Verve stays resident (12 hours).
const AUTO_UPDATE_CHECK_INTERVAL_SECS: i64 = 12 * 60 * 60;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Starts an automatic release check once initial bootstrap settles and then every
    /// [`AUTO_UPDATE_CHECK_INTERVAL_SECS`] while Verve stays resident, unless automatic checks
    /// are disabled or an update is already being downloaded or installed.
    pub(in crate::coordinator) fn schedule_due_update_check(&mut self) {
        if !self.is_initial_bootstrap_settled() {
            return;
        }
        if !self.config.auto_check_updates_on_boot || !self.local.auto_check_updates {
            return;
        }
        let now = now_unix_secs();
        let due = self
            .last_auto_update_check_unix_secs
            .is_none_or(|last| now.saturating_sub(last) >= AUTO_UPDATE_CHECK_INTERVAL_SECS);
        if !due {
            return;
        }
        let snap = self.snapshots.snapshot();
        if snap.runtime.update.stage.is_busy()
            || matches!(snap.runtime.update.stage, UpdateStage::Checking)
        {
            return;
        }
        self.last_auto_update_check_unix_secs = Some(now);
        self.spawn_check_for_updates(true, None);
    }

    /// Removes installers left in `runtime/updates` by earlier sessions (installed, abandoned
    /// or partially downloaded). Nothing is in flight at boot, so the whole directory is stale.
    pub(in crate::coordinator) fn cleanup_stale_update_installers(&self) {
        let dir = self.config_manager.runtime_dir().join("updates");
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&dir) {
            Ok(()) => tracing::debug!(path = %dir.display(), "removed stale update installers"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "failed to remove stale update installers");
            }
        });
    }

    /// Spawns GitHub release check off `run_loop` and merges the result back into `RuntimeSlice::update`.
    pub(super) fn spawn_check_for_updates(
        &mut self,
        automatic: bool,
        reply: Option<oneshot::Sender<Result<UpdateCheckResult, CoreError>>>,
    ) {
        if self.update_check_in_flight {
            if !automatic {
                send_reply(
                    "check_for_updates",
                    reply,
                    Err(CoreError::UpdateCheck(
                        "an update check is already in progress".into(),
                    )),
                );
            }
            return;
        }
        self.update_check_in_flight = true;
        self.snapshots.publish_runtime(|runtime| {
            if !runtime.update.stage.is_busy() {
                runtime.update.stage = UpdateStage::Checking;
            }
        });

        let portable = self.config.portable_mode;
        let checker = Arc::clone(&self.update_checker);
        let kernel_proxy = self.running_kernel_proxy();
        let tun_dns_lookup = self.capture_tun_direct_dns_lookup();
        let cancel = self.shutdown_token.child_token();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                checked = checker.check_latest_with_proxy(
                    env!("CARGO_PKG_VERSION"),
                    kernel_proxy,
                    direct_bypass,
                ) => checked.map(|mut release| {
                    if portable {
                        release.installer_asset = None;
                    }
                    release
                }),
            };
            let _ = internal_tx.send(InternalEvent::UpdateChecked {
                automatic,
                result,
                reply,
            });
        });
    }

    /// Spawns streaming download + SHA-256 verification of the matched NSIS installer off `run_loop`.
    pub(super) fn spawn_download_update(
        &mut self,
        reply: Option<oneshot::Sender<Result<PathBuf, CoreError>>>,
    ) {
        let snap = self.snapshots.snapshot();
        let Some(latest) = snap.runtime.update.latest.as_ref() else {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "check for updates before downloading".into(),
                )),
            );
            return;
        };
        if !latest.has_update {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "application is already up to date".into(),
                )),
            );
            return;
        }
        let Some(asset) = latest.installer_asset.clone() else {
            send_reply(
                "download_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "no Windows NSIS installer asset was published for this release".into(),
                )),
            );
            return;
        };

        self.installer_receipt = None;
        let (download_id, download_cancel) = self.begin_update_task();
        let total_hint = asset.size_bytes;
        self.snapshots.publish_runtime(|runtime| {
            runtime.update.stage = UpdateStage::Downloading {
                downloaded_bytes: 0,
                total_bytes: total_hint,
            };
        });

        let downloader = Arc::clone(&self.update_downloader);
        let kernel_proxy = self.running_kernel_proxy();
        let tun_dns_lookup = self.capture_tun_direct_dns_lookup();
        let dest_dir = self.config_manager.runtime_dir().join("updates");
        let snapshots = Arc::clone(&self.snapshots);
        let internal_tx = self.internal_tx.clone();

        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let progress_snapshots = Arc::clone(&snapshots);
            let progress_cancel = download_cancel.clone();
            let on_progress = Arc::new(move |progress: UpdateProgress| {
                if progress_cancel.is_cancelled() {
                    return;
                }
                progress_snapshots.publish_runtime(|runtime| {
                    if !progress_cancel.is_cancelled()
                        && matches!(runtime.update.stage, UpdateStage::Downloading { .. })
                    {
                        runtime.update.stage = UpdateStage::Downloading {
                            downloaded_bytes: progress.downloaded_bytes,
                            total_bytes: progress.total_bytes,
                        };
                    }
                });
            });

            let result = downloader
                .download_for_install(
                    &asset,
                    &dest_dir,
                    download_cancel.clone(),
                    on_progress,
                    kernel_proxy,
                    direct_bypass,
                )
                .await;
            let cancelled = download_cancel.is_cancelled();
            let _ = internal_tx.send(InternalEvent::UpdateDownloaded {
                download_id,
                cancelled,
                result,
                reply,
            });
        });
    }

    /// Cancels any active installer download task and restores the update stage.
    pub(super) fn handle_cancel_update_download(&mut self) {
        if let Some((_, token)) = self.active_update_download.take() {
            self.installer_receipt = None;
            token.cancel();
        }
        self.snapshots.publish_runtime(|runtime| {
            if matches!(
                runtime.update.stage,
                UpdateStage::Downloading { .. } | UpdateStage::Verifying
            ) {
                runtime.update.stage =
                    if runtime.update.latest.as_ref().is_some_and(|r| r.has_update) {
                        UpdateStage::Available
                    } else {
                        UpdateStage::Idle
                    };
            }
        });
    }

    fn begin_update_task(&mut self) -> (u64, tokio_util::sync::CancellationToken) {
        if let Some((_, prev_cancel)) = self.active_update_download.take() {
            prev_cancel.cancel();
        }
        let download_id = self.next_update_download_id;
        self.next_update_download_id = self.next_update_download_id.wrapping_add(1).max(1);
        let download_cancel = self.shutdown_token.child_token();
        self.active_update_download = Some((download_id, download_cancel.clone()));

        (download_id, download_cancel)
    }

    pub(super) fn spawn_install_verification(
        &mut self,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let snap = self.snapshots.snapshot();
        let Some(receipt) = self.installer_receipt.clone().filter(|receipt| {
            snap.runtime.update.ready_installer_path() == Some(receipt.path.as_path())
        }) else {
            send_reply(
                "install_update",
                reply,
                Err(CoreError::UpdateCheck(
                    "no verified installer is ready to launch".into(),
                )),
            );
            return;
        };
        if self.service_maintenance.is_some() {
            send_reply("install_update", reply, Err(Self::installer_busy()));
            return;
        }
        let (id, cancel) = self.begin_update_task();
        self.snapshots
            .publish_runtime(|runtime| runtime.update.stage = UpdateStage::Verifying);
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || receipt.verify(&cancel))
                .await
                .unwrap_or(Err(CoreError::ChannelClosed));
            let _ =
                tx.send(crate::coordinator::InternalEvent::InstallerVerified { id, result, reply });
        });
    }

    fn installer_busy() -> CoreError {
        CoreError::UpdateCheck(
            "service maintenance in progress; retry installation when it completes".into(),
        )
    }

    pub(in crate::coordinator) async fn finish_install_verification(
        &mut self,
        id: u64,
        result: Result<std::fs::File, CoreError>,
    ) -> Result<(), CoreError> {
        if !self
            .active_update_download
            .as_ref()
            .is_some_and(|(current, token)| *current == id && !token.is_cancelled())
        {
            return Err(CoreError::UpdateCheck(
                "update verification cancelled".into(),
            ));
        }
        self.active_update_download = None;
        let guard = result.inspect_err(|err| {
            self.installer_receipt = None;
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::Failed {
                    message: err.to_string(),
                };
            });
        })?;
        let installer_path = self
            .installer_receipt
            .as_ref()
            .ok_or(CoreError::ChannelClosed)?
            .path
            .clone();
        if self.service_maintenance.is_some() {
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::ReadyToInstall { installer_path }
            });
            return Err(Self::installer_busy());
        }
        self.installer_receipt = None;
        let snap = self.snapshots.snapshot();

        // Record pre-install runtime state so a failed installer launch (such as cancelled UAC)
        // can automatically restore the kernel and OS system proxy instead of leaving the user
        // offline.
        let was_running = self.supervisor.is_running()
            || self.kernel_expected_running
            || snap.runtime.kernel_running;
        let desired_sysproxy = self.syncable.system_proxy_enabled;

        // Gracefully restore OS system proxy and stop Mihomo before handing off to NSIS.
        self.reset_crash_recovery();
        let stopped = if self.supervisor.is_running() {
            self.handle_stop_kernel().await
        } else {
            self.disable_os_sysproxy_best_effort("install_update").await;
            Ok(())
        };

        let launched =
            stopped.and_then(|()| self.update_installer.launch_installer(&installer_path));
        drop(guard);
        if let Err(err) = launched {
            tracing::warn!(
                error = %err,
                was_running,
                desired_sysproxy,
                "update handoff failed; rolling back kernel and system proxy"
            );
            if was_running {
                let _ = self.supervisor.refresh_running().await;
                let kernel_restored = if self.supervisor.is_running()
                    && self.snapshots.snapshot().runtime.kernel_running
                {
                    true
                } else {
                    match self.handle_start_kernel().await {
                        Ok(pid) => {
                            tracing::info!(
                                pid,
                                "restored proxy kernel after update handoff failure"
                            );
                            true
                        }
                        Err(restart_err) => {
                            tracing::warn!(
                                error = %restart_err,
                                "failed to restore proxy kernel after update handoff failure"
                            );
                            self.disable_os_sysproxy_best_effort("install_update_rollback_failed")
                                .await;
                            false
                        }
                    }
                };
                if kernel_restored
                    && desired_sysproxy
                    && !self.sysproxy_applied
                    && let Err(proxy_err) = self.apply_os_sysproxy_enabled().await
                {
                    tracing::warn!(
                        error = %proxy_err,
                        "failed to restore OS system proxy after update handoff failure"
                    );
                }
            }

            let msg = err.to_string();
            self.snapshots.publish_runtime(|runtime| {
                runtime.update.stage = UpdateStage::Failed { message: msg };
            });
            return Err(err);
        }
        self.snapshots.publish_runtime(|runtime| {
            runtime.update.stage = UpdateStage::Installing;
        });
        Ok(())
    }
}
