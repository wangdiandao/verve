//! Routing mode patches and committed YAML synchronization.

use std::sync::Arc;

use verve_kernel::{KernelSupervisor, ProxyKernel, ProxyMode};

use crate::coordinator::{AppCoordinator, proxy_mode_to_str};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Switches global proxy mode via fast `PATCH /configs` (`<5ms`), persists `settings.toml`,
    /// updates committed `active.yaml` (and re-stages it in Service Mode so rollback never
    /// silently reverts the proxy mode), honors `auto_close_connections`, and refreshes proxies
    /// when switching to `ProxyMode::Global` so `GLOBAL.now` stays up-to-date.
    pub(in crate::coordinator) async fn handle_set_proxy_mode(
        &mut self,
        mode: ProxyMode,
    ) -> Result<(), CoreError> {
        let mode_str = proxy_mode_to_str(mode).to_owned();
        let mode_changed = self.syncable.proxy_mode != mode_str;

        if self.supervisor.is_running() {
            self.kernel.set_mode(mode).await?;
        }

        self.syncable.proxy_mode = mode_str.clone();
        self.config_manager.save_syncable(&self.syncable)?;

        // Keep committed `active.yaml` (and service-staged copy) in sync with the new mode so
        // subsequent restarts or rollbacks never revert to a stale proxy mode.
        let runtime_dir = self.config_manager.runtime_dir();
        let active_path = runtime_dir.join("active.yaml");
        if active_path.is_file()
            && let Ok(existing) = tokio::fs::read_to_string(&active_path).await
        {
            let updated = update_yaml_top_level_mode(&existing, &mode_str);
            if updated != existing {
                let write_path = active_path.clone();
                match tokio::task::spawn_blocking(move || {
                    verve_config::atomic_write_str(&write_path, &updated)
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::debug!(error = %err, "failed to update active.yaml mode");
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "failed to join active.yaml mode update");
                    }
                }
            }
            if matches!(self.supervisor, KernelSupervisor::Service(_))
                && let Err(err) = self
                    .supervisor
                    .stage_runtime(&active_path, &runtime_dir)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed to re-stage service active.yaml after proxy mode change"
                );
            }
        }

        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = mode;
        });
        if mode_changed {
            self.mark_exit_ip_stale();
        }
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        if self.supervisor.is_running() {
            if mode_changed && self.syncable.auto_close_connections {
                if let Err(err) = self.kernel.close_connection(None).await {
                    tracing::warn!(
                        error = %err,
                        "auto_close_connections after proxy mode change failed"
                    );
                } else {
                    self.snapshots.publish_activity(|activity| {
                        activity.connections = Arc::new(Vec::new());
                    });
                }
            }
            if mode == ProxyMode::Global
                && let Err(err) = self.refresh_proxies_internal().await
            {
                tracing::debug!(
                    error = %err,
                    "proxy topology refresh after switching to Global mode failed"
                );
            }
        }

        Ok(())
    }
}

/// Updates (or prepends) the top-level `mode:` scalar in a compiled `active.yaml` document
/// without running a full recompile or `mihomo -t` preflight.
fn update_yaml_top_level_mode(yaml: &str, mode_str: &str) -> String {
    let line_ending = if yaml.contains("\r\n") { "\r\n" } else { "\n" };
    let mut replaced = false;
    let mut out = String::with_capacity(yaml.len() + 16);
    for segment in yaml.split_inclusive('\n') {
        let stripped = segment.trim_end_matches(['\r', '\n']);
        if !replaced
            && !stripped.starts_with([' ', '\t', '#'])
            && let Some(rest) = stripped.strip_prefix("mode:")
            && (rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            out.push_str("mode: ");
            out.push_str(mode_str);
            out.push_str(line_ending);
            replaced = true;
            continue;
        }
        out.push_str(segment);
    }
    if !replaced {
        let mut prefixed = String::with_capacity(yaml.len() + mode_str.len() + 10);
        prefixed.push_str("mode: ");
        prefixed.push_str(mode_str);
        prefixed.push_str(line_ending);
        prefixed.push_str(yaml);
        return prefixed;
    }
    out
}
