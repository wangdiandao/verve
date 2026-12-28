//! Local backup, WebDAV sync, log cleanup, updates, diagnostics, memory trim, and shutdown commands.

use std::collections::BTreeSet;
use std::path::PathBuf;

use tokio::sync::oneshot;
use verve_config::WebDavConfig;
use verve_sync::{BackupMeta, LocalSafetySnapshot};

use crate::client_import::{ClientImportPart, ClientImportPlan, ClientImportReport, ImportClient};
use crate::commands::{AppCommand, AppDirectories, CommandBus};
use crate::diagnostics::DiagnosticPreview;
use crate::error::CoreError;
use crate::updater::UpdateCheckResult;

/// Maintenance, backup, sync, diagnostics, and shutdown commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum MaintenanceCommand {
    /// Inspect or run the device-only backup schedule.
    LocalBackup {
        /// Requested operation.
        action: crate::LocalBackupAction,
        /// Updated device status.
        reply: oneshot::Sender<Result<crate::LocalBackupStatus, CoreError>>,
    },
    /// Immediately prunes rotated log files older than the configured retention period.
    CleanupLogsNow {
        /// Optional reply channel receiving the count of deleted expired log files.
        reply: Option<oneshot::Sender<Result<usize, CoreError>>>,
    },
    /// Exports an encrypted backup archive of the syncable domain to `dest_path`.
    ExportLocalBackup {
        /// Destination `.verve-backup` file path.
        dest_path: PathBuf,
        /// Encryption passphrase used for Argon2id + AES-256-GCM.
        passphrase: String,
        /// Optional reply channel receiving [`BackupMeta`].
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    },
    /// Check a local or WebDAV backup before any file changes.
    PreviewBackupRestore {
        /// Archive location.
        source: crate::RestoreSource,
        /// User-entered backup passphrase. WebDAV can use the saved value.
        passphrase: Option<String>,
        /// One-shot restore plan.
        reply: oneshot::Sender<Result<crate::RestorePreview, CoreError>>,
    },
    /// Commit a reviewed archive.
    ApplyBackupRestore {
        /// Single-use preview bound to this coordinator.
        preview: Box<crate::RestorePreview>,
        /// Completion status.
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    /// Lists managed automatic local safety snapshots (`pre-restore-*` and `import-*`) under
    /// `backups/`, sorted newest-first.
    ListLocalSafetySnapshots {
        /// Optional reply channel receiving available [`LocalSafetySnapshot`] entries.
        reply: Option<oneshot::Sender<Result<Vec<LocalSafetySnapshot>, CoreError>>>,
    },
    /// Restores a managed local safety snapshot by `id` (for one-click Undo Restore or reverting
    /// a multi-client import) without creating another recursive `pre-restore-*` snapshot.
    RestoreLocalSafetySnapshot {
        /// Snapshot directory identifier under `backups/`.
        id: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates and persists machine-local WebDAV configuration in `local.toml`.
    UpdateWebDavSettings {
        /// Updated machine-local WebDAV settings.
        webdav: WebDavConfig,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Tests connectivity and authentication against the supplied WebDAV endpoint.
    TestWebDavConnection {
        /// Candidate WebDAV settings to probe.
        webdav: WebDavConfig,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Creates an encrypted syncable backup snapshot and uploads it to the WebDAV backend.
    WebDavBackupNow {
        /// Optional passphrase overriding `local.webdav.backup_passphrase`.
        passphrase: Option<String>,
        /// Optional reply channel receiving the uploaded [`BackupMeta`].
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    },
    /// Lists remote backup snapshots from the configured WebDAV backend sorted newest-first.
    WebDavListSnapshots {
        /// Optional reply channel receiving available [`BackupMeta`] entries.
        reply: Option<oneshot::Sender<Result<Vec<BackupMeta>, CoreError>>>,
    },
    /// Deletes a remote WebDAV backup snapshot by `id`.
    WebDavDeleteSnapshot {
        /// Remote snapshot identifier to delete.
        id: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Reads an external client's data directory (or supported `.zip` backup archive) into a
    /// read-only [`ClientImportPlan`] without writing anything.
    PlanClientImport {
        /// External client format to parse.
        client: ImportClient,
        /// Source data directory or `.zip` backup archive; `None` uses `client`'s default
        /// location for the current user.
        dir: Option<PathBuf>,
        /// Optional reply channel receiving the plan.
        reply: Option<oneshot::Sender<Result<ClientImportPlan, CoreError>>>,
    },
    /// Backs up Verve's data, then applies the selected parts of a [`ClientImportPlan`]
    /// independently through the regular profile, override, DNS, network, and settings handlers.
    ApplyClientImport {
        /// Plan returned by [`MaintenanceCommand::PlanClientImport`].
        plan: Box<ClientImportPlan>,
        /// Parts to apply.
        parts: BTreeSet<ClientImportPart>,
        /// Optional reply channel receiving the [`ClientImportReport`].
        reply: Option<oneshot::Sender<Result<ClientImportReport, CoreError>>>,
    },
    /// Returns managed application directory paths (`data`, `logs`, `runtime`, `profiles`, etc.).
    GetAppDirectories {
        /// Optional reply channel receiving [`AppDirectories`].
        reply: Option<oneshot::Sender<Result<AppDirectories, CoreError>>>,
    },
    /// Checks upstream GitHub Releases for a newer version of Verve.
    CheckForUpdates {
        /// Optional reply channel receiving [`UpdateCheckResult`].
        reply: Option<oneshot::Sender<Result<UpdateCheckResult, CoreError>>>,
    },
    /// Downloads and SHA-256 verifies the matched Windows NSIS installer for the latest checked release.
    DownloadUpdate {
        /// Optional reply channel receiving the verified local installer path.
        reply: Option<oneshot::Sender<Result<PathBuf, CoreError>>>,
    },
    /// Cancels any currently in-flight update installer download.
    CancelUpdateDownload {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Launches the downloaded and verified Windows NSIS installer.
    InstallUpdate {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Builds a sanitized in-memory diagnostic preview without writing to disk.
    BuildDiagnosticPreview {
        /// Optional reply channel receiving [`DiagnosticPreview`].
        reply: Option<oneshot::Sender<Result<DiagnosticPreview, CoreError>>>,
    },
    /// Atomically exports a sanitized diagnostic `.zip` bundle to `output_path`.
    ExportDiagnosticBundle {
        /// Destination `.zip` archive path.
        output_path: PathBuf,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Releases transient `ActivitySlice::connections` and `ActivitySlice::rules` caches
    /// (preserving closed connection history) and hints the OS to trim the process working set.
    TrimIdleMemory {
        /// Optional reply channel receiving whether the OS accepted the working-set trim request.
        reply: Option<oneshot::Sender<Result<bool, CoreError>>>,
    },
    /// Cancels telemetry streams, stops the kernel if running, and exits the coordinator loop.
    Shutdown {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Urgent OS session-ending (logoff/shutdown) cleanup: disables OS system proxy immediately
    /// and stops the kernel within a hard 2-second deadline before exiting the coordinator loop.
    SessionEnding {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
}

impl CommandBus {
    /// Inspect or run this device's encrypted backup schedule.
    pub async fn local_backup(
        &self,
        action: crate::LocalBackupAction,
    ) -> Result<crate::LocalBackupStatus, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::LocalBackup { action, reply })
        })
        .await
    }

    /// Prunes rotated log files older than the configured retention period.
    pub async fn cleanup_logs_now(&self) -> Result<usize, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::CleanupLogsNow { reply: Some(reply) })
        })
        .await
    }

    /// Reads an external client's data directory or backup archive (`client`'s default location
    /// when `dir` is `None`) into a read-only import plan.
    pub async fn plan_client_import(
        &self,
        client: ImportClient,
        dir: Option<PathBuf>,
    ) -> Result<ClientImportPlan, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::PlanClientImport {
                client,
                dir,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Backs up Verve's data and applies the selected `parts` of a client import plan.
    pub async fn apply_client_import(
        &self,
        plan: ClientImportPlan,
        parts: BTreeSet<ClientImportPart>,
    ) -> Result<ClientImportReport, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::ApplyClientImport {
                plan: Box::new(plan),
                parts,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Exports an encrypted backup archive of the syncable domain to `dest_path`.
    pub async fn export_local_backup(
        &self,
        dest_path: impl Into<PathBuf>,
        passphrase: impl Into<String>,
    ) -> Result<BackupMeta, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::ExportLocalBackup {
                dest_path: dest_path.into(),
                passphrase: passphrase.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Decrypts and restores a local `.verve-backup` archive into the syncable domain.
    pub async fn restore_local_backup(
        &self,
        src_path: impl Into<PathBuf>,
        passphrase: impl Into<String>,
    ) -> Result<(), CoreError> {
        let preview = self
            .preview_backup_restore(
                crate::RestoreSource::Local(src_path.into()),
                Some(passphrase.into()),
            )
            .await?;
        self.apply_backup_restore(preview).await
    }

    /// Download if needed and prepare an immutable archive without touching local settings.
    pub async fn preview_backup_restore(
        &self,
        source: crate::RestoreSource,
        passphrase: Option<String>,
    ) -> Result<crate::RestorePreview, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::PreviewBackupRestore {
                source,
                passphrase,
                reply,
            })
        })
        .await
    }

    /// Consume the reviewed backup without reading the source again.
    pub async fn apply_backup_restore(
        &self,
        preview: crate::RestorePreview,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::ApplyBackupRestore {
                preview: Box::new(preview),
                reply,
            })
        })
        .await
    }

    /// Lists managed automatic local safety snapshots (`pre-restore-*` and `import-*`) sorted
    /// newest-first.
    pub async fn list_local_safety_snapshots(&self) -> Result<Vec<LocalSafetySnapshot>, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::ListLocalSafetySnapshots {
                reply: Some(reply),
            })
        })
        .await
    }

    /// Restores a managed local safety snapshot by `id` (e.g. for one-click Undo Restore)
    /// without generating a recursive `pre-restore-*` snapshot.
    pub async fn restore_local_safety_snapshot(
        &self,
        id: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::RestoreLocalSafetySnapshot {
                id: id.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists machine-local WebDAV configuration in `local.toml`.
    pub async fn update_webdav_settings(&self, webdav: WebDavConfig) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::UpdateWebDavSettings {
                webdav,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Probes WebDAV server connectivity and authentication.
    pub async fn test_webdav_connection(&self, webdav: WebDavConfig) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::TestWebDavConnection {
                webdav,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Packs, encrypts, and uploads a new backup snapshot to WebDAV.
    pub async fn webdav_backup_now(
        &self,
        passphrase: Option<String>,
    ) -> Result<BackupMeta, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::WebDavBackupNow {
                passphrase,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Lists available remote snapshots from the configured WebDAV backend.
    pub async fn webdav_list_snapshots(&self) -> Result<Vec<BackupMeta>, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::WebDavListSnapshots { reply: Some(reply) })
        })
        .await
    }

    /// Downloads, decrypts, and restores a remote WebDAV snapshot by `id`.
    pub async fn webdav_restore_snapshot(
        &self,
        id: impl Into<String>,
        passphrase: Option<String>,
    ) -> Result<(), CoreError> {
        let preview = self
            .preview_backup_restore(crate::RestoreSource::WebDav(id.into()), passphrase)
            .await?;
        self.apply_backup_restore(preview).await
    }

    /// Deletes a remote WebDAV snapshot by `id`.
    pub async fn webdav_delete_snapshot(&self, id: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::WebDavDeleteSnapshot {
                id: id.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Queries Verve's managed application directory paths.
    pub async fn get_app_directories(&self) -> Result<AppDirectories, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::GetAppDirectories { reply: Some(reply) })
        })
        .await
    }

    /// Checks upstream GitHub Releases for a newer Verve version.
    pub async fn check_for_updates(&self) -> Result<UpdateCheckResult, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::CheckForUpdates { reply: Some(reply) })
        })
        .await
    }

    /// Downloads and SHA-256 verifies the matched Windows NSIS installer for the latest checked release.
    pub async fn download_update(&self) -> Result<PathBuf, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::DownloadUpdate { reply: Some(reply) })
        })
        .await
    }

    /// Cancels an in-flight update installer download, if any.
    pub async fn cancel_update_download(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::CancelUpdateDownload { reply: Some(reply) })
        })
        .await
    }

    /// Launches the downloaded and verified Windows NSIS installer.
    pub async fn install_update(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::InstallUpdate { reply: Some(reply) })
        })
        .await
    }

    /// Builds a sanitized in-memory diagnostic preview for user inspection prior to export.
    pub async fn build_diagnostic_preview(&self) -> Result<DiagnosticPreview, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::BuildDiagnosticPreview {
                reply: Some(reply),
            })
        })
        .await
    }

    /// Atomically builds and writes a sanitized diagnostic `.zip` bundle to `output_path`.
    pub async fn export_diagnostic_bundle(
        &self,
        output_path: impl Into<PathBuf>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::ExportDiagnosticBundle {
                output_path: output_path.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Clears transient active connections and rules caches and hints the OS to trim the working set.
    pub async fn trim_idle_memory(&self) -> Result<bool, CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::TrimIdleMemory { reply: Some(reply) })
        })
        .await
    }

    /// Gracefully shuts down telemetry streams, any running kernel, and the coordinator loop.
    pub async fn shutdown(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::Shutdown { reply: Some(reply) })
        })
        .await
    }

    /// Runs urgent OS session-ending cleanup (disable OS system proxy + stop kernel within a 2s
    /// hard deadline) and exits the coordinator loop.
    pub async fn session_ending(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Maintenance(MaintenanceCommand::SessionEnding { reply: Some(reply) })
        })
        .await
    }

    /// Best-effort non-blocking dispatch of [`MaintenanceCommand::SessionEnding`].
    pub fn try_session_ending(&self) -> Result<(), CoreError> {
        self.try_dispatch(AppCommand::Maintenance(MaintenanceCommand::SessionEnding {
            reply: None,
        }))
    }
}
