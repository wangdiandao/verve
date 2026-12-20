//! First-start geo database gate: seeds missing GeoIP / GeoSite / ASN databases from bundled
//! application resources first (for offline first starts), and if any database required by the
//! compiled configuration is still missing, downloads it in the background while deferring the
//! start (and its reply) so the coordinator loop never blocks.

use std::sync::Arc;

use verve_kernel::ProxyKernel;

use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{AppCoordinator, InternalEvent, send_reply};
use crate::error::CoreError;
use crate::geo::{
    GeoDataState, GeoFile, all_geo_files_present, missing_geo_files, required_geo_files,
    seed_missing_geo_files,
};
use crate::subscription::ProxyCredentials;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Seeds any missing databases in `files` from `config.bundled_geo_data_dir` into the runtime
    /// directory on a blocking thread, never overwriting existing files.
    pub(super) async fn seed_bundled_geo_files(&mut self, files: &[GeoFile]) -> usize {
        let Some(bundled_dir) = self.config.bundled_geo_data_dir.clone() else {
            return 0;
        };
        let runtime_dir = self.config_manager.runtime_dir();
        let missing = missing_geo_files(&runtime_dir, files);
        if missing.is_empty() {
            return 0;
        }
        tokio::task::spawn_blocking(move || {
            seed_missing_geo_files(&bundled_dir, &runtime_dir, &missing)
        })
        .await
        .unwrap_or_default()
    }

    /// Runs `action` now, or queues it behind a (new or in-flight) geo database download when
    /// databases required by the active profile are still missing from the runtime directory
    /// after bundled seeding.
    pub(super) async fn start_with_geo_gate(&mut self, action: DeferredStart) {
        if self.geo_download_in_flight {
            self.deferred_starts.push(action);
            return;
        }
        match self.missing_geo_files_for_start().await {
            Some(missing) if !missing.is_empty() && self.geo_downloader.is_some() => {
                self.deferred_starts.push(action);
                self.spawn_geo_download(missing);
            }
            _ => self.run_start_action(action).await,
        }
    }

    /// Returns the running local kernel proxy endpoint + optional Basic credentials when the
    /// kernel is currently running, so GeoData downloads can tunnel through the active proxy
    /// before falling back to OS proxy and direct `.no_proxy()`.
    pub(super) fn running_kernel_proxy(&self) -> Option<(String, Option<ProxyCredentials>)> {
        if !self.supervisor.is_running() {
            return None;
        }
        let proxy_url = format!("http://127.0.0.1:{}", self.syncable.mixed_port);
        let active_path = self.config_manager.runtime_dir().join("active.yaml");
        let auth = std::fs::read_to_string(active_path)
            .ok()
            .and_then(|yaml| ProxyCredentials::from_config_yaml(&yaml));
        Some((proxy_url, auth))
    }

    /// Ensures any GeoIP / GeoSite / ASN databases required by `profile_id` are seeded from
    /// bundled assets or downloaded before `mihomo -t` preflight runs, even when the kernel is
    /// already running (for example when switching to a newly imported profile that introduces
    /// `GEOSITE` or `IP-ASN` rules).
    pub(super) async fn ensure_geo_files_for_profile(&mut self, profile_id: &str) {
        let Some(missing) = self.missing_geo_files_for_profile(profile_id).await else {
            return;
        };
        if missing.is_empty() {
            return;
        }
        let Some(downloader) = self.geo_downloader.clone() else {
            return;
        };

        let names: Vec<&str> = missing.iter().map(|file| file.name).collect();
        tracing::info!(
            profile_id,
            files = ?names,
            "downloading missing geo databases before activating profile"
        );
        let runtime_dir = self.config_manager.runtime_dir();
        let snapshots = Arc::clone(&self.snapshots);
        let kernel_proxy = self.running_kernel_proxy();
        let shutdown = self.shutdown_token.clone();
        let on_progress = move |state: GeoDataState| {
            snapshots.publish_runtime(|runtime| runtime.geo_data = state);
        };
        let proxy_ref = kernel_proxy
            .as_ref()
            .map(|(url, auth)| (url.as_str(), auth.as_ref()));
        let res = tokio::select! {
            res = downloader.download_missing_with_proxy(&runtime_dir, &missing, proxy_ref, &on_progress) => res,
            () = shutdown.cancelled() => Err(CoreError::GeoData("cancelled by shutdown".into())),
        };
        match res {
            Ok(written) => {
                tracing::info!(
                    profile_id,
                    written,
                    "geo databases ready for profile switch"
                );
                self.snapshots
                    .publish_runtime(|runtime| runtime.geo_data = GeoDataState::Idle);
            }
            Err(err) => {
                tracing::warn!(
                    profile_id,
                    error = %err,
                    "geo database download before profile switch failed; continuing with profile compile"
                );
                let message = err.to_string();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.geo_data = GeoDataState::Failed { message };
                });
            }
        }
    }

    /// Returns the geo databases the active profile needs but the runtime directory still lacks
    /// after seeding from `bundled_geo_data_dir`, or `None` when the gate does not apply
    /// (disabled, no profile, or the profile does not compile; the regular start path reports
    /// compile errors).
    async fn missing_geo_files_for_start(&mut self) -> Option<Vec<GeoFile>> {
        let active_id = self.syncable.active_profile_id.clone()?;
        self.missing_geo_files_for_profile(&active_id).await
    }

    async fn missing_geo_files_for_profile(&mut self, profile_id: &str) -> Option<Vec<GeoFile>> {
        if self.geo_downloader.is_none() && self.config.bundled_geo_data_dir.is_none() {
            return None;
        }
        let runtime_dir = self.config_manager.runtime_dir();
        if all_geo_files_present(&runtime_dir) {
            return None;
        }

        // Compile without the `mihomo -t` preflight (which would itself try to download the
        // missing databases) just to learn which databases the final config references.
        let (_profile, raw_yaml, ctx) = self.build_compile_inputs(profile_id).ok()?;
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await.ok()?;
        let yaml = report.yaml?;
        let required = required_geo_files(&yaml);
        let missing = missing_geo_files(&runtime_dir, &required);
        if missing.is_empty() {
            return Some(Vec::new());
        }
        self.seed_bundled_geo_files(&missing).await;
        Some(missing_geo_files(&runtime_dir, &required))
    }

    fn spawn_geo_download(&mut self, missing: Vec<GeoFile>) {
        let Some(downloader) = self.geo_downloader.clone() else {
            return;
        };
        let names: Vec<&str> = missing.iter().map(|file| file.name).collect();
        tracing::info!(files = ?names, "downloading missing geo databases before kernel start");

        self.geo_download_in_flight = true;
        let runtime_dir = self.config_manager.runtime_dir();
        let snapshots = Arc::clone(&self.snapshots);
        let tx = self.internal_tx.clone();
        let shutdown = self.shutdown_token.clone();
        let kernel_proxy = self.running_kernel_proxy();
        tokio::spawn(async move {
            let progress_snapshots = Arc::clone(&snapshots);
            let on_progress = move |state: GeoDataState| {
                progress_snapshots.publish_runtime(|runtime| runtime.geo_data = state);
            };
            let proxy_ref = kernel_proxy
                .as_ref()
                .map(|(url, auth)| (url.as_str(), auth.as_ref()));
            let result = tokio::select! {
                res = downloader.download_missing_with_proxy(&runtime_dir, &missing, proxy_ref, &on_progress) => res,
                () = shutdown.cancelled() => Err(CoreError::GeoData("cancelled by shutdown".into())),
            };
            let _ = tx.send(InternalEvent::GeoDataPrepared { result });
        });
    }

    /// Completes a geo database download and runs every start that waited for it.
    ///
    /// A failed download is surfaced in `RuntimeSlice::geo_data`, but the start is still
    /// attempted: Mihomo can fall back to its own download and reports a precise error if not.
    pub(super) async fn finish_geo_download(&mut self, result: Result<usize, CoreError>) {
        self.geo_download_in_flight = false;
        let failed = match result {
            Ok(written) => {
                tracing::info!(written, "geo databases ready");
                self.snapshots
                    .publish_runtime(|runtime| runtime.geo_data = GeoDataState::Idle);
                false
            }
            Err(err) => {
                tracing::warn!(error = %err, "geo database download failed; starting the kernel anyway");
                let message = err.to_string();
                self.snapshots.publish_runtime(|runtime| {
                    runtime.geo_data = GeoDataState::Failed { message };
                });
                true
            }
        };

        let queued = std::mem::take(&mut self.deferred_starts);
        let had_bootstrap = queued
            .iter()
            .any(|item| matches!(item, DeferredStart::Bootstrap(_)));
        self.run_coalesced_deferred_starts(queued).await;

        if failed && self.kernel_expected_running {
            // The kernel came up regardless (it fetched the data itself); drop the stale failure.
            self.snapshots
                .publish_runtime(|runtime| runtime.geo_data = GeoDataState::Idle);
        } else if failed
            && had_bootstrap
            && !self.kernel_expected_running
            && !self.supervisor.is_running()
            && self.boot_service_retry.is_none()
        {
            // Offline cold boot failed after a GeoData download failure; retry once when network returns.
            self.pending_network_boot_retry = true;
        }
        if had_bootstrap && self.boot_service_retry.is_none() {
            self.mark_initial_bootstrap_settled("geo_bootstrap_finished");
        }
    }

    /// Coalesces multiple `DeferredStart` requests queued while geo databases were downloading
    /// into a single underlying start/restart/bootstrap execution so duplicate callers do not
    /// trigger redundant restarts or `AlreadyRunning` errors.
    async fn run_coalesced_deferred_starts(&mut self, queued: Vec<DeferredStart>) {
        if queued.is_empty() {
            return;
        }
        if queued.len() == 1 {
            if let Some(action) = queued.into_iter().next() {
                self.run_start_action(action).await;
            }
            return;
        }

        let mut has_restart = false;
        let mut has_bootstrap = false;
        let mut pid_replies = Vec::new();
        let mut bootstrap_replies = Vec::new();
        for action in queued {
            match action {
                DeferredStart::Start(reply) => pid_replies.push(("start_kernel", reply)),
                DeferredStart::Restart(reply) => {
                    has_restart = true;
                    pid_replies.push(("restart_kernel", reply));
                }
                DeferredStart::Bootstrap(reply) => {
                    has_bootstrap = true;
                    bootstrap_replies.push(reply);
                }
            }
        }

        let outcome: Result<u32, CoreError> = if has_restart {
            self.handle_restart_kernel().await
        } else if has_bootstrap {
            match self.handle_bootstrap_runtime().await {
                Ok(()) => Ok(self.supervisor.pid().unwrap_or(0)),
                Err(err) => Err(err),
            }
        } else {
            self.handle_start_kernel().await
        };

        if let Err(ref err) = outcome {
            tracing::warn!(error = %err, "coalesced deferred kernel start/restart failed");
            self.snapshots.publish_runtime(|r| r.set_core_error(err));
        }

        let err_msg = outcome.as_ref().err().map(ToString::to_string);
        for (action_name, reply) in pid_replies {
            let res = match (&outcome, &err_msg) {
                (Ok(pid), _) => Ok(*pid),
                (Err(_), Some(msg)) => Err(CoreError::Kernel(verve_kernel::KernelError::Protocol(
                    msg.clone(),
                ))),
                (Err(_), None) => unreachable!(),
            };
            send_reply(action_name, reply, res);
        }
        for reply in bootstrap_replies {
            let res = match (&outcome, &err_msg) {
                (Ok(_), _) => Ok(()),
                (Err(_), Some(msg)) => Err(CoreError::Kernel(verve_kernel::KernelError::Protocol(
                    msg.clone(),
                ))),
                (Err(_), None) => unreachable!(),
            };
            send_reply("bootstrap_runtime", reply, res);
        }
    }
}
