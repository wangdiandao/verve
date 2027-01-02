//! Apply committed configurations, recover the last known good revision and publish metadata.

use std::path::Path;

use verve_compiler::{CommittedConfig, CompilerPipeline};
use verve_kernel::{KernelError, KernelSupervisor, ProxyKernel};

use super::clear_stopped_runtime;
use crate::coordinator::apply::{
    ApplyPlan, compiled_metadata, patch_touches_tun, plan_config_apply,
};
use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::error::CoreError;
use crate::snapshot::ServiceStatus;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Records that the running kernel fell back to (or kept) its previous valid configuration
    /// because compiling or reloading the new configuration failed.
    pub(in crate::coordinator) fn set_running_previous_revision(&self, reason: String) {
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
    pub(in crate::coordinator) async fn compile_reload_and_refresh_active(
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
    pub(in crate::coordinator) async fn apply_committed_and_refresh_active(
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
    pub(in crate::coordinator) async fn reload_or_rollback_active(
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

    pub(in crate::coordinator) fn publish_compiled_metadata(
        &mut self,
        yaml: &str,
        profile: Option<&str>,
    ) {
        let (relays, rules, files) =
            compiled_metadata(&self.config_manager.runtime_dir(), yaml, profile);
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
                clear_stopped_runtime(runtime);
                if is_service && matches!(runtime.service_status, ServiceStatus::Available { .. }) {
                    runtime.service_status = ServiceStatus::Available { running_pid: None };
                }
            });
        } else {
            self.set_running_previous_revision(original_err.to_string());
        }
    }
}
