//! First-start geo database gate: before a user-initiated kernel start, downloads the GeoIP /
//! GeoSite / ASN databases the compiled configuration needs in the background, deferring the
//! start (and its reply) until the download finishes so the coordinator loop never blocks.

use std::sync::Arc;

use verve_kernel::ProxyKernel;

use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{AppCoordinator, InternalEvent};
use crate::error::CoreError;
use crate::geo::{
    GeoDataState, GeoFile, all_geo_files_present, missing_geo_files, required_geo_files,
};

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Runs `action` now, or queues it behind a (new or in-flight) geo database download when
    /// databases required by the active profile are missing from the runtime directory.
    pub(super) async fn start_with_geo_gate(&mut self, action: DeferredStart) {
        if self.geo_download_in_flight {
            self.deferred_starts.push(action);
            return;
        }
        match self.missing_geo_files_for_start().await {
            Some(missing) if !missing.is_empty() => {
                self.deferred_starts.push(action);
                self.spawn_geo_download(missing);
            }
            _ => self.run_start_action(action).await,
        }
    }

    /// Returns the geo databases the active profile needs but the runtime directory lacks, or
    /// `None` when the gate does not apply (disabled, no profile, kernel already running, or the
    /// profile does not compile; the regular start path reports compile errors).
    async fn missing_geo_files_for_start(&mut self) -> Option<Vec<GeoFile>> {
        self.geo_downloader.as_ref()?;
        let active_id = self.syncable.active_profile_id.clone()?;
        if self.supervisor.is_running() {
            return None;
        }
        let runtime_dir = self.config_manager.runtime_dir();
        if all_geo_files_present(&runtime_dir) {
            return None;
        }

        // Compile without the `mihomo -t` preflight (which would itself try to download the
        // missing databases) just to learn which databases the final config references.
        let (_profile, raw_yaml, ctx) = self.build_compile_inputs(&active_id).ok()?;
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await.ok()?;
        let yaml = report.yaml?;
        let required = required_geo_files(&yaml);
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
        tokio::spawn(async move {
            let progress_snapshots = Arc::clone(&snapshots);
            let on_progress = move |state: GeoDataState| {
                progress_snapshots.publish_runtime(|runtime| runtime.geo_data = state);
            };
            let result = tokio::select! {
                res = downloader.download_missing(&runtime_dir, &missing, &on_progress) => res,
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

        for action in std::mem::take(&mut self.deferred_starts) {
            self.run_start_action(action).await;
        }

        if failed && self.kernel_expected_running {
            // The kernel came up regardless (it fetched the data itself); drop the stale failure.
            self.snapshots
                .publish_runtime(|runtime| runtime.geo_data = GeoDataState::Idle);
        }
    }
}
