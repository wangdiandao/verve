//! Maintenance command dispatch and shared TUN routing inputs.

mod activity;
mod backups;
mod diagnostics;
mod exit_ip;
mod logs;
mod preferences;
mod service_mode;
mod updates;
mod webdav;

pub(super) use backups::resolve_backup_passphrase;
pub(super) use webdav::{
    WEBDAV_FAILURE_BACKOFF_BASE_SECS, WebDavBackupOutcome, WebDavSyncScheduleState,
    load_webdav_sync_state, webdav_failure_backoff_secs,
};

use std::sync::Arc;

use verve_kernel::ProxyKernel;

use crate::commands::MaintenanceCommand;
use crate::coordinator::{AppCoordinator, send_reply};
use crate::direct_bypass::{DirectDnsLookup, make_kernel_dns_lookup};

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_maintenance_command(
        &mut self,
        command: MaintenanceCommand,
    ) -> bool {
        match command {
            MaintenanceCommand::LocalBackup { action, reply } => {
                self.local_backup_command(action, reply)
            }
            MaintenanceCommand::CleanupLogsNow { reply } => {
                let res = self.handle_cleanup_logs_now().await;
                send_reply("cleanup_logs_now", reply, res);
            }
            MaintenanceCommand::ExportLocalBackup {
                dest_path,
                passphrase,
                reply,
            } => {
                let res = self.handle_export_local_backup(dest_path, passphrase).await;
                send_reply("export_local_backup", reply, res);
            }
            MaintenanceCommand::PreviewBackupRestore {
                source,
                passphrase,
                reply,
            } => self.spawn_backup_preview(source, passphrase, reply),
            MaintenanceCommand::ApplyBackupRestore { preview, reply } => {
                let result = self.apply_backup_preview(*preview).await;
                send_reply("apply_backup_restore", Some(reply), result);
            }
            MaintenanceCommand::ListLocalSafetySnapshots { reply } => {
                let res = self.handle_list_local_safety_snapshots().await;
                send_reply("list_local_safety_snapshots", reply, res);
            }
            MaintenanceCommand::RestoreLocalSafetySnapshot { id, reply } => {
                let res = self.handle_restore_local_safety_snapshot(id).await;
                send_reply("restore_local_safety_snapshot", reply, res);
            }
            MaintenanceCommand::UpdateWebDavSettings { webdav, reply } => {
                let res = self.handle_update_webdav_settings(webdav);
                send_reply("update_webdav_settings", reply, res);
            }
            MaintenanceCommand::TestWebDavConnection { webdav, reply } => {
                self.spawn_test_webdav_connection(webdav, reply);
            }
            MaintenanceCommand::WebDavBackupNow { passphrase, reply } => {
                self.spawn_webdav_backup_now(passphrase, reply);
            }
            MaintenanceCommand::WebDavListSnapshots { reply } => {
                self.spawn_webdav_list_snapshots(reply);
            }
            MaintenanceCommand::WebDavDeleteSnapshot { id, reply } => {
                self.spawn_webdav_delete_snapshot(id, reply);
            }
            MaintenanceCommand::PlanClientImport { client, dir, reply } => {
                let res = self.handle_plan_client_import(client, dir).await;
                send_reply("plan_client_import", reply, res);
            }
            MaintenanceCommand::ApplyClientImport { plan, parts, reply } => {
                let res = self.handle_apply_client_import(*plan, parts).await;
                send_reply("apply_client_import", reply, res);
            }
            MaintenanceCommand::GetAppDirectories { reply } => {
                let res = Ok(self.handle_get_app_directories());
                send_reply("get_app_directories", reply, res);
            }
            MaintenanceCommand::CheckForUpdates { reply } => {
                self.spawn_check_for_updates(false, reply);
            }
            MaintenanceCommand::DownloadUpdate { reply } => {
                self.spawn_download_update(reply);
            }
            MaintenanceCommand::CancelUpdateDownload { reply } => {
                self.handle_cancel_update_download();
                send_reply("cancel_update_download", reply, Ok(()));
            }
            MaintenanceCommand::InstallUpdate { reply } => {
                self.spawn_install_verification(reply);
            }
            MaintenanceCommand::BuildDiagnosticPreview { reply } => {
                let res = self.handle_build_diagnostic_preview().await;
                send_reply("build_diagnostic_preview", reply, res);
            }
            MaintenanceCommand::ExportDiagnosticBundle { output_path, reply } => {
                let res = self.handle_export_diagnostic_bundle(output_path).await;
                send_reply("export_diagnostic_bundle", reply, res);
            }
            MaintenanceCommand::TrimIdleMemory { reply } => {
                let res = Ok(self.handle_trim_idle_memory());
                send_reply("trim_idle_memory", reply, res);
            }
            MaintenanceCommand::Shutdown { reply } => {
                let res = self.handle_shutdown().await;
                send_reply("shutdown", reply, res);
                return true;
            }
            MaintenanceCommand::SessionEnding { reply } => {
                let res = self.handle_session_ending().await;
                send_reply("session_ending", reply, res);
                return true;
            }
        }
        false
    }

    fn capture_tun_direct_dns_lookup(&self) -> Option<DirectDnsLookup> {
        let snapshot = self.snapshots.snapshot();
        let runtime = &snapshot.runtime;
        let tun_active = self.supervisor.is_running()
            && (runtime.tun_enabled || (self.syncable.tun_enabled && runtime.tun_verifying));
        tun_active.then(|| make_kernel_dns_lookup(Arc::clone(&self.kernel)))
    }
}
