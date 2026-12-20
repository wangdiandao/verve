//! First-start geo database gate: seeds missing GeoIP / GeoSite / ASN databases from bundled
//! application resources first (for offline first starts), and if any database required by the
//! compiled configuration is still missing, downloads it in the background while deferring the
//! start (and its reply) so the coordinator loop never blocks.

use std::sync::Arc;

use serde::Serialize;
use tokio::sync::oneshot;
use verve_config::{KV_META_GEO_LAST_CHECKED, KV_META_GEO_LAST_RESULT};
use verve_kernel::{KernelSupervisor, ProxyKernel};

use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs, send_reply};
use crate::direct_bypass::{DirectDnsLookup, discover_direct_bypass_async, make_kernel_dns_lookup};
use crate::error::CoreError;
use crate::geo::{
    GeoDataState, GeoFile, GeoUpdateBatchOutcome, all_geo_files_present, apply_pending_geo_updates,
    count_pending_geo_files, detect_custom_geox_urls, missing_geo_files, required_geo_files,
    seed_missing_geo_files, select_geo_update_files,
};
use crate::http::redact_urls_in_error_text;
use crate::subscription::ProxyCredentials;

/// Compact JSON payload persisted in `state.db` `kv_meta` under [`KV_META_GEO_LAST_RESULT`].
#[derive(Debug, Clone, Serialize)]
struct PersistedGeoUpdateResult {
    at_unix_secs: i64,
    automatic: bool,
    ok: bool,
    updated: usize,
    skipped_up_to_date: usize,
    staged_pending: usize,
    used_custom_geox_url: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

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

    /// Returns a kernel-backed real-IP DNS lookup callback when TUN is active so GeoData
    /// downloads can bypass TUN Fake-IP hijacking via [`crate::direct_bypass::DirectBypass`].
    fn capture_geo_tun_dns_lookup(&self) -> Option<DirectDnsLookup> {
        let tun_active = self.supervisor.is_running()
            && (self.syncable.tun_enabled || self.snapshots.snapshot().runtime.tun_enabled);
        tun_active.then(|| make_kernel_dns_lookup(Arc::clone(&self.kernel)))
    }

    fn current_geo_unix_secs(&self) -> i64 {
        self.config
            .geo_clock
            .as_ref()
            .map_or_else(now_unix_secs, |clock| clock())
    }

    /// Applies any staged `<name>.pending` geo database updates before starting/restarting Mihomo.
    pub(super) async fn apply_pending_geo_updates_blocking(&mut self) -> usize {
        let runtime_dir = self.config_manager.runtime_dir();
        let applied = tokio::task::spawn_blocking(move || apply_pending_geo_updates(&runtime_dir))
            .await
            .unwrap_or_default();
        if applied > 0 {
            let remaining = count_pending_geo_files(&self.config_manager.runtime_dir());
            self.snapshots.publish_runtime(|runtime| {
                if matches!(runtime.geo_data, GeoDataState::PendingRestart { .. }) {
                    runtime.geo_data = if remaining > 0 {
                        GeoDataState::PendingRestart {
                            pending_count: u32::try_from(remaining).unwrap_or(u32::MAX),
                        }
                    } else {
                        GeoDataState::Idle
                    };
                }
            });
        }
        applied
    }

    /// Schedules a background GeoData update check if online geo updates are permitted,
    /// `syncable.geo_auto_update_interval_days > 0`, and the persisted `kv_meta` check interval
    /// (`geo:last_checked`) has elapsed.
    pub(super) fn schedule_due_geo_update(&mut self) {
        if !self.config.allow_online_geo_download || self.geo_downloader.is_none() {
            return;
        }
        if self.geo_download_in_flight {
            return;
        }
        let days = self.syncable.geo_auto_update_interval_days;
        if days == 0 {
            return;
        }
        let interval_secs = i64::from(days).saturating_mul(86_400);
        let now = self.current_geo_unix_secs();
        let last_checked = self
            .state_store
            .get_kv_meta(KV_META_GEO_LAST_CHECKED)
            .ok()
            .flatten()
            .and_then(|(raw, updated_at)| raw.trim().parse::<i64>().ok().or(Some(updated_at)));
        let due = last_checked.is_none_or(|ts| now.saturating_sub(ts) >= interval_secs);
        if !due {
            return;
        }
        self.spawn_unified_geo_update(true, None);
    }

    /// Unified GeoData updater handling both manual (`KernelCommand::UpdateGeoData`) and
    /// scheduled background checks under the shared `geo_download_in_flight` single-flight guard.
    pub(super) fn spawn_unified_geo_update(
        &mut self,
        automatic: bool,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        if self.geo_download_in_flight {
            if !automatic {
                send_reply(
                    "update_geodata",
                    reply,
                    Err(CoreError::InvalidInput(
                        "a GeoData update is already in progress".into(),
                    )),
                );
            }
            return;
        }

        let Some(downloader) = self.geo_downloader.clone() else {
            if automatic {
                return;
            }
            // Headless configs without `geo_data_sources` preserve direct `ProxyKernel::update_geodata`
            // forwarding for manual requests.
            let kernel = Arc::clone(&self.kernel);
            let cancel = self.shutdown_token.child_token();
            tokio::spawn(async move {
                let res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                    res = kernel.update_geodata() => res.map_err(CoreError::from),
                };
                send_reply("update_geodata", reply, res);
            });
            return;
        };

        let runtime_dir = self.config_manager.runtime_dir();
        let active_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).ok();
        let custom_geox = active_yaml
            .as_deref()
            .map(detect_custom_geox_urls)
            .unwrap_or_default();
        let files = select_geo_update_files(&runtime_dir, active_yaml.as_deref());

        let names: Vec<&str> = files.iter().map(|f| f.name).collect();
        tracing::info!(
            automatic,
            files = ?names,
            has_custom_geox = !custom_geox.is_empty(),
            "starting unified GeoData update"
        );

        self.geo_download_in_flight = true;
        let snapshots = Arc::clone(&self.snapshots);
        let tx = self.internal_tx.clone();
        let shutdown = self.shutdown_token.clone();
        let kernel_proxy = self.running_kernel_proxy();
        let tun_dns_lookup = self.capture_geo_tun_dns_lookup();

        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let progress_snapshots = Arc::clone(&snapshots);
            let on_progress = move |state: GeoDataState| {
                progress_snapshots.publish_runtime(|runtime| runtime.geo_data = state);
            };
            let proxy_ref = kernel_proxy
                .as_ref()
                .map(|(url, auth)| (url.as_str(), auth.as_ref()));
            let result = tokio::select! {
                biased;
                () = shutdown.cancelled() => Err(CoreError::ChannelClosed),
                res = downloader.update_geo_files_inner(
                    &runtime_dir,
                    &files,
                    &custom_geox,
                    true,
                    proxy_ref,
                    direct_bypass.as_ref(),
                    &on_progress,
                ) => res,
            };
            let _ = tx.send(InternalEvent::GeoDataUpdated {
                automatic,
                result,
                reply,
            });
        });
    }

    pub(super) async fn finish_unified_geo_update(
        &mut self,
        automatic: bool,
        result: Result<GeoUpdateBatchOutcome, CoreError>,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        self.geo_download_in_flight = false;
        let now = self.current_geo_unix_secs();

        let mut batch = match result {
            Ok(batch) => batch,
            Err(CoreError::ChannelClosed) => {
                self.snapshots
                    .publish_runtime(|runtime| runtime.geo_data = GeoDataState::Idle);
                send_reply("update_geodata", reply, Err(CoreError::ChannelClosed));
                return;
            }
            Err(err) => {
                let redacted = redact_urls_in_error_text(&err.to_string());
                self.persist_geo_kv_meta(
                    now,
                    &PersistedGeoUpdateResult {
                        at_unix_secs: now,
                        automatic,
                        ok: false,
                        updated: 0,
                        skipped_up_to_date: 0,
                        staged_pending: 0,
                        used_custom_geox_url: false,
                        error: Some(redacted.clone()),
                    },
                );
                self.snapshots.publish_runtime(|runtime| {
                    runtime.geo_data = GeoDataState::Failed { message: redacted };
                });
                send_reply("update_geodata", reply, Err(err));
                return;
            }
        };

        // If a custom `geox-url` failed while the kernel is running, allow one fallback to
        // Mihomo's `POST /configs/geo` without silently replacing the user's custom URL with
        // `meta-rules-dat`.
        if batch.custom_geox_failed && self.supervisor.is_running() {
            match self.kernel.update_geodata().await {
                Ok(()) => {
                    tracing::info!(
                        "custom geox-url direct download failed; running kernel POST /configs/geo fallback succeeded"
                    );
                    batch.errors.clear();
                    batch.summary.updated = batch.summary.updated.max(1);
                }
                Err(fallback_err) => {
                    tracing::warn!(
                        error = %fallback_err,
                        "running kernel POST /configs/geo fallback also failed"
                    );
                    batch
                        .errors
                        .push(format!("kernel fallback: {fallback_err}"));
                }
            }
        }

        // If any files were updated live while Mihomo is running, reload config (staging in
        // Service Mode) so Mihomo picks up the new databases without disconnecting users.
        if batch.summary.updated > 0 && self.supervisor.is_running() {
            let runtime_dir = self.config_manager.runtime_dir();
            let active_path = runtime_dir.join("active.yaml");
            if active_path.is_file() {
                let reload_target = if matches!(self.supervisor, KernelSupervisor::Service(_)) {
                    match self
                        .supervisor
                        .stage_runtime(&active_path, &runtime_dir)
                        .await
                    {
                        Ok(Some(staged)) => staged.config_path,
                        Ok(None) => active_path.clone(),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "service StageRuntime after GeoData update failed; reloading live path"
                            );
                            active_path.clone()
                        }
                    }
                } else {
                    active_path
                };
                if let Err(err) = self.kernel.reload_config(&reload_target).await {
                    tracing::warn!(
                        error = %err,
                        "kernel reload after GeoData update failed; databases will apply on next reload/restart"
                    );
                }
            }
        }

        let pending_total = count_pending_geo_files(&self.config_manager.runtime_dir());
        let ok = batch.errors.is_empty();
        let error_summary = (!ok).then(|| redact_urls_in_error_text(&batch.errors.join(" | ")));

        self.persist_geo_kv_meta(
            now,
            &PersistedGeoUpdateResult {
                at_unix_secs: now,
                automatic,
                ok,
                updated: batch.summary.updated,
                skipped_up_to_date: batch.summary.skipped_up_to_date,
                staged_pending: batch.summary.staged_pending,
                used_custom_geox_url: batch.summary.used_custom_geox_url,
                error: error_summary.clone(),
            },
        );

        // Background scheduled updates NEVER auto-restart the kernel when files are locked;
        // both automatic and manual locked updates surface `GeoDataState::PendingRestart`.
        let next_state = if let Some(message) = error_summary.clone() {
            GeoDataState::Failed { message }
        } else if pending_total > 0 {
            GeoDataState::PendingRestart {
                pending_count: u32::try_from(pending_total).unwrap_or(u32::MAX),
            }
        } else {
            GeoDataState::Idle
        };

        self.snapshots.publish_runtime(|runtime| {
            runtime.geo_data = next_state;
        });

        let reply_res = match error_summary {
            Some(msg) => Err(CoreError::GeoData(msg)),
            None => Ok(()),
        };
        send_reply("update_geodata", reply, reply_res);
    }

    fn persist_geo_kv_meta(&self, now_unix: i64, result: &PersistedGeoUpdateResult) {
        if let Err(err) =
            self.state_store
                .set_kv_meta(KV_META_GEO_LAST_CHECKED, &now_unix.to_string(), now_unix)
        {
            tracing::warn!(error = %err, "failed to persist kv_meta `{KV_META_GEO_LAST_CHECKED}`");
        }
        if let Ok(mut json) = serde_json::to_string(result) {
            if json.len() > 2048 {
                let mut end = 2000;
                while end > 0 && !json.is_char_boundary(end) {
                    end -= 1;
                }
                json.truncate(end);
            }
            if let Err(err) = self
                .state_store
                .set_kv_meta(KV_META_GEO_LAST_RESULT, &json, now_unix)
            {
                tracing::warn!(error = %err, "failed to persist kv_meta `{KV_META_GEO_LAST_RESULT}`");
            }
        }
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
        let tun_dns_lookup = self.capture_geo_tun_dns_lookup();
        let shutdown = self.shutdown_token.clone();
        let on_progress = move |state: GeoDataState| {
            snapshots.publish_runtime(|runtime| runtime.geo_data = state);
        };
        let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
        let proxy_ref = kernel_proxy
            .as_ref()
            .map(|(url, auth)| (url.as_str(), auth.as_ref()));
        let res = tokio::select! {
            res = downloader.download_missing_with_options(
                &runtime_dir,
                &missing,
                proxy_ref,
                direct_bypass.as_ref(),
                &on_progress,
            ) => res,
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
        let tun_dns_lookup = self.capture_geo_tun_dns_lookup();
        tokio::spawn(async move {
            let direct_bypass = discover_direct_bypass_async(tun_dns_lookup).await;
            let progress_snapshots = Arc::clone(&snapshots);
            let on_progress = move |state: GeoDataState| {
                progress_snapshots.publish_runtime(|runtime| runtime.geo_data = state);
            };
            let proxy_ref = kernel_proxy
                .as_ref()
                .map(|(url, auth)| (url.as_str(), auth.as_ref()));
            let result = tokio::select! {
                res = downloader.download_missing_with_options(
                    &runtime_dir,
                    &missing,
                    proxy_ref,
                    direct_bypass.as_ref(),
                    &on_progress,
                ) => res,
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
