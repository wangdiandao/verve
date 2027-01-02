//! OS proxy takeover, restoration and DNS cache invalidation.

use std::time::Instant;

use verve_kernel::ProxyKernel;

use crate::coordinator::AppCoordinator;
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(in crate::coordinator) async fn apply_proxy_target(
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
    pub(in crate::coordinator) async fn apply_os_sysproxy_enabled(
        &mut self,
    ) -> Result<(), CoreError> {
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
    pub(in crate::coordinator) async fn disable_os_sysproxy(&mut self) -> Result<(), CoreError> {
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
    pub(in crate::coordinator) async fn disable_os_sysproxy_best_effort(
        &mut self,
        reason: &'static str,
    ) {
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
pub(in crate::coordinator) async fn flush_dns_cache_best_effort(reason: &'static str) {
    let _ = tokio::task::spawn_blocking(move || {
        if let Err(err) = verve_sys::flush_dns_cache() {
            tracing::debug!(reason, error = %err, "best-effort OS DNS cache flush failed");
        }
    })
    .await;
}
