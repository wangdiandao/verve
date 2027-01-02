//! App directory lookup, diagnostic preview and bundle export.

use std::path::PathBuf;

use verve_kernel::ProxyKernel;

use crate::commands::AppDirectories;
use crate::coordinator::AppCoordinator;
use crate::diagnostics::{
    DiagnosticBuildInput, DiagnosticPreview, build_diagnostic_preview, install_mode_label,
    read_sanitized_latest_crash_log, write_diagnostic_bundle_zip,
};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn handle_get_app_directories(&self) -> AppDirectories {
        AppDirectories {
            data_dir: self.config_manager.root_dir().to_path_buf(),
            logs_dir: self.config_manager.logs_dir(),
            runtime_dir: self.config_manager.runtime_dir(),
            profiles_dir: self.config_manager.profiles_dir(),
            overrides_dir: self.config_manager.overrides_dir(),
            backups_dir: self.config_manager.backups_dir(),
        }
    }

    fn capture_diagnostic_input(&self) -> DiagnosticBuildInput {
        let snap = self.snapshots.snapshot();
        DiagnosticBuildInput {
            syncable: self.syncable.clone(),
            local: self.local.clone(),
            runtime_dir: self.config_manager.runtime_dir(),
            logs_dir: self.config_manager.logs_dir(),
            takeover: crate::TakeoverDiagnostics::capture(
                &self.syncable,
                &snap.runtime,
                self.local.service_mode_enabled,
            ),
            kernel_version: snap.runtime.kernel_version.clone(),
            proxy_mode: snap.runtime.proxy_mode,
            mixed_port: snap.runtime.mixed_port,
            service_status: snap.runtime.service_status.clone(),
            active_profile_id: snap.runtime.active_profile_id.clone(),
            active_profile_name: snap.runtime.active_profile_name.clone(),
            has_control_endpoint: snap.runtime.control_endpoint.is_some(),
            active_connections_count: snap.activity.connections.len(),
            closed_connections_count: snap.activity.closed_connections.len(),
            rules_count: snap.activity.rules.len(),
            logs: (*snap.activity.logs).clone(),
            install_mode: install_mode_label(self.config.portable_mode),
            update_state: snap.runtime.update.clone(),
            profile_fetch_diagnostics: snap.profiles.last_fetch_diagnostics.clone(),
        }
    }

    pub(super) async fn handle_build_diagnostic_preview(
        &mut self,
    ) -> Result<DiagnosticPreview, CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || build_diagnostic_preview(input))
            .await
            .map_err(|_| CoreError::ChannelClosed)?
    }

    pub(super) async fn handle_export_diagnostic_bundle(
        &mut self,
        output_path: PathBuf,
    ) -> Result<(), CoreError> {
        let input = self.capture_diagnostic_input();
        tokio::task::spawn_blocking(move || {
            let crash_log = read_sanitized_latest_crash_log(&input);
            let preview = build_diagnostic_preview(input)?;
            let crash_ref = crash_log
                .as_ref()
                .map(|(name, body)| (name.as_str(), body.as_str()));
            write_diagnostic_bundle_zip(&preview, crash_ref, &output_path)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)?
    }
}
