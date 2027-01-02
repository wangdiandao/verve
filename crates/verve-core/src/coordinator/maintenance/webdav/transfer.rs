//! WebDAV archive creation, upload and automatic snapshot retention.

use crate::coordinator::maintenance::resolve_backup_passphrase;

use tokio::sync::oneshot;
use verve_kernel::ProxyKernel;
use verve_sync::{
    BackupMeta, DynBackupBackend, KEEP_AUTO_SNAPSHOTS, create_encrypted_archive_with_fingerprint,
    select_auto_snapshots_to_prune, syncable_fingerprint,
};

use crate::coordinator::{AppCoordinator, InternalEvent, send_reply};
use crate::error::CoreError;

/// Outcome produced by the background WebDAV backup task.
pub(crate) enum WebDavBackupOutcome {
    Uploaded {
        meta: BackupMeta,
        fingerprint: String,
    },
    SkippedUnchanged {
        fingerprint: String,
    },
}

impl<K: ProxyKernel> AppCoordinator<K> {
    /// Spawns encrypted archive creation & WebDAV upload off `run_loop` with single-flight guard.
    pub(in crate::coordinator::maintenance) fn spawn_webdav_backup_now(
        &mut self,
        passphrase: Option<String>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        self.spawn_webdav_backup_internal(false, passphrase, reply);
    }

    pub(super) fn spawn_webdav_backup_internal(
        &mut self,
        automatic: bool,
        passphrase: Option<String>,
        reply: Option<oneshot::Sender<Result<BackupMeta, CoreError>>>,
    ) {
        if self.backup_busy() {
            send_reply(
                "webdav_backup_now",
                reply,
                Err(CoreError::InvalidInput(
                    "a WebDAV backup or restore is already in progress".into(),
                )),
            );
            return;
        }
        let prepared =
            resolve_backup_passphrase(passphrase.as_deref(), &self.local.webdav.backup_passphrase)
                .and_then(|pass| self.resolve_backup_backend().map(|backend| (pass, backend)));
        let (resolved_pass, backend) = match prepared {
            Ok(prepared) => prepared,
            Err(err) => {
                if automatic {
                    self.finish_webdav_backup(true, Err(err), None);
                } else {
                    send_reply("webdav_backup_now", reply, Err(err));
                }
                return;
            }
        };

        self.webdav_backup_in_flight = true;
        self.snapshots.publish_runtime(|runtime| {
            runtime.webdav_backing_up = true;
        });

        let manager = self.config_manager.clone();
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        let expected_fingerprint = automatic
            .then(|| self.webdav_sync_state.last_fingerprint())
            .flatten();
        let kdf_params = self.config.webdav_kdf_params_override.unwrap_or_default();
        let created_at_override = self
            .config
            .webdav_clock
            .as_ref()
            .map(|clock| u64::try_from(clock().max(0)).unwrap_or(0));

        tokio::spawn(async move {
            enum PreparedBackup {
                SkippedUnchanged {
                    fingerprint: String,
                },
                Ready {
                    archive: Vec<u8>,
                    meta: BackupMeta,
                    fingerprint: String,
                },
            }

            let work = async move {
                let prepared =
                    tokio::task::spawn_blocking(move || -> Result<PreparedBackup, CoreError> {
                        if automatic && let Some(expected_fp) = expected_fingerprint.as_deref() {
                            let current_fp = syncable_fingerprint(&manager)?;
                            if current_fp == expected_fp {
                                return Ok(PreparedBackup::SkippedUnchanged {
                                    fingerprint: current_fp,
                                });
                            }
                        }
                        let (archive, meta, fingerprint) =
                            create_encrypted_archive_with_fingerprint(
                                &manager,
                                &resolved_pass,
                                kdf_params,
                                automatic,
                                created_at_override,
                            )?;
                        Ok(PreparedBackup::Ready {
                            archive,
                            meta,
                            fingerprint,
                        })
                    })
                    .await
                    .map_err(|_| CoreError::ChannelClosed)??;

                match prepared {
                    PreparedBackup::SkippedUnchanged { fingerprint } => {
                        Ok(WebDavBackupOutcome::SkippedUnchanged { fingerprint })
                    }
                    PreparedBackup::Ready {
                        archive,
                        meta,
                        fingerprint,
                    } => {
                        backend.push_snapshot_boxed(&archive, &meta).await?;
                        if automatic {
                            prune_automatic_snapshots(&*backend).await;
                        }
                        Ok(WebDavBackupOutcome::Uploaded { meta, fingerprint })
                    }
                }
            };

            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = work => res,
            };

            let _ = tx.send(InternalEvent::WebDavBackup {
                automatic,
                outcome,
                reply,
            });
        });
    }
}

async fn prune_automatic_snapshots(backend: &dyn DynBackupBackend) {
    let snapshots = match backend.list_snapshots_boxed().await {
        Ok(snapshots) => snapshots,
        Err(err) => {
            tracing::warn!(error = %err, "best-effort WebDAV auto-snapshot retention list failed");
            return;
        }
    };
    for id in select_auto_snapshots_to_prune(&snapshots, KEEP_AUTO_SNAPSHOTS) {
        if let Err(err) = backend.delete_snapshot_boxed(&id).await {
            tracing::warn!(snapshot_id = %id, error = %err, "best-effort WebDAV auto-snapshot retention delete failed");
        }
    }
}
