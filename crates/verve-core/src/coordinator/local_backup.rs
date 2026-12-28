//! Scheduled local archives. The coordinator owns the schedule and serializes backup jobs.
use super::{AppCoordinator, InternalEvent, maintenance::webdav_failure_backoff_secs};
use crate::{
    CoreError,
    commands::{OverrideCompileReport, OverrideTarget},
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};
use tokio::sync::oneshot;
use verve_config::{LocalBackupCredential, StateStore};
use verve_kernel::ProxyKernel;
use verve_sync::{LocalAutoBackup, SyncError, create_local_auto_backup};

const KEY: &str = "device:local_backup_v1";
type Reply = oneshot::Sender<Result<LocalBackupStatus, CoreError>>;

/// Operations on the local schedule. Passphrases never appear in debug output.
pub enum LocalBackupAction {
    /// Inspect the last verified archive and retry status.
    Status,
    /// Validate credentials and immediately create or verify a backup.
    Enable {
        /// Delay between checks in minutes.
        minutes: u32,
        /// Omit to retain the current credential.
        passphrase: Option<String>,
    },
    /// Remove the schedule and its credential, keeping existing archives.
    Disable,
    /// Ignore backoff for a single attempt.
    Run,
}
impl fmt::Debug for LocalBackupAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Status => "Status",
            Self::Enable { .. } => "Enable",
            Self::Disable => "Disable",
            Self::Run => "Run",
        })
    }
}

/// Safe error categories for the settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalBackupFailure {
    /// Missing or unreadable local credential.
    Credential,
    /// Archive failed validation or decryption.
    Archive,
    /// Local file or worker error.
    Storage,
}

/// Device-only schedule status without credentials.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalBackupStatus {
    /// Configured check interval, or disabled.
    pub minutes: Option<u32>,
    /// Most recent verified archive.
    pub path: Option<PathBuf>,
    /// Timestamp of the verified archive, unchanged on a deduplicated check.
    pub created_at: Option<u64>,
    /// Earliest next scheduled check in Unix seconds.
    pub next_check: Option<i64>,
    /// Last failed attempt, cleared on success.
    pub failure: Option<LocalBackupFailure>,
    /// Whether a local job is running.
    #[serde(skip)]
    pub running: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Schedule {
    status: LocalBackupStatus,
    credential: Option<LocalBackupCredential>,
    failures: u32,
    #[serde(skip)]
    observed_writes: u64,
}
impl Schedule {
    pub(super) fn load(store: &StateStore) -> Self {
        match store.get_kv_meta(KEY) {
            Ok(None) => Self::default(),
            Ok(Some((s, _))) => serde_json::from_str(&s).unwrap_or_else(|_| Self::unavailable()),
            Err(_) => Self::unavailable(),
        }
    }
    fn unavailable() -> Self {
        Self {
            status: LocalBackupStatus {
                failure: Some(LocalBackupFailure::Storage),
                ..Default::default()
            },
            ..Default::default()
        }
    }
    fn save(&self, store: &StateStore, now: i64) -> Result<(), CoreError> {
        let json = serde_json::to_string(self)
            .map_err(|_| CoreError::InvalidInput("invalid local backup schedule".into()))?;
        store.set_kv_meta(KEY, &json, now)?;
        Ok(())
    }
    fn observe_edits(&mut self, writes: u64, now: i64) -> bool {
        if self.observed_writes == writes || self.status.running || self.status.minutes.is_none() {
            return false;
        }
        self.observed_writes = writes;
        let due = now.saturating_add(30);
        if self.failures == 0 && self.status.next_check.is_some_and(|t| due < t) {
            self.status.next_check = Some(due);
            return true;
        }
        false
    }

    fn complete(&mut self, now: i64, result: &Result<LocalAutoBackup, CoreError>) {
        self.status.running = false;
        let interval = i64::from(self.status.minutes.unwrap_or(1)) * 60;
        let delay = match result {
            Ok(archive) => {
                self.status.path = Some(archive.path.clone());
                self.status.created_at = Some(archive.created_at_unix_secs);
                self.status.failure = None;
                self.failures = 0;
                interval
            }
            Err(err) => {
                self.failures = self.failures.saturating_add(1);
                self.status.failure = Some(match err {
                    CoreError::Config(_) => LocalBackupFailure::Credential,
                    CoreError::Sync(
                        SyncError::InvalidPassphraseOrCorrupt(_) | SyncError::InvalidArchive(_),
                    ) => LocalBackupFailure::Archive,
                    _ => LocalBackupFailure::Storage,
                });
                webdav_failure_backoff_secs(interval, self.failures, 60)
            }
        };
        self.status.next_check = Some(now.saturating_add(delay));
    }
}

type EditReply<T> = Option<oneshot::Sender<Result<T, CoreError>>>;

pub(super) enum Edit {
    Save(OverrideTarget, String, EditReply<OverrideCompileReport>),
    Delete(String, EditReply<()>),
}

impl Edit {
    fn reject(self, err: CoreError) {
        match self {
            Self::Save(_, _, reply) => super::send_reply("save_override_content", reply, Err(err)),
            Self::Delete(_, reply) => super::send_reply("delete_profile", reply, Err(err)),
        }
    }

    async fn apply<K: ProxyKernel>(self, app: &mut AppCoordinator<K>) {
        match self {
            Self::Save(target, content, reply) => {
                if !reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    let result = app.handle_save_override_content(target, content).await;
                    super::send_reply("save_override_content", reply, result);
                }
            }
            Self::Delete(id, reply) => {
                if !reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
                    let result = app.handle_delete_profile(&id).await;
                    super::send_reply("delete_profile", reply, result);
                }
            }
        }
    }
}

enum Request {
    Scheduled,
    Manual(Reply),
    Checkpoint(Edit),
}

pub(crate) struct Completed {
    proposed: Option<Schedule>,
    outcome: Result<LocalAutoBackup, CoreError>,
    request: Request,
    writes: u64,
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn backup_busy(&self) -> bool {
        self.local_backup.status.running
            || self.webdav_backup_in_flight
            || self.webdav_restore_in_flight
    }
    pub(super) fn observe_backup_edits(&mut self) {
        if self.local_backup.status.minutes.is_none() || self.local_backup.status.running {
            return;
        }
        let writes = self.config_manager.syncable_writes();
        if writes == self.local_backup.observed_writes {
            return;
        }
        let now = self.current_webdav_unix_secs();
        if self.local_backup.observe_edits(writes, now)
            && self.local_backup.save(&self.state_store, now).is_err()
        {
            tracing::warn!("could not persist earlier backup deadline");
        }
    }

    pub(super) fn schedule_local_backup(&mut self) {
        let status = &self.local_backup.status;
        if !self.backup_busy()
            && status.minutes.is_some()
            && status
                .next_check
                .is_none_or(|t| self.current_webdav_unix_secs() >= t)
        {
            self.start_local_backup(None, Request::Scheduled);
        }
    }
    pub(super) fn local_backup_command(&mut self, action: LocalBackupAction, reply: Reply) {
        if matches!(action, LocalBackupAction::Status) {
            let _ = reply.send(Ok(self.local_backup.status.clone()));
            return;
        }
        if self.backup_busy() {
            let _ = reply.send(Err(CoreError::InvalidInput(
                "backup or restore already running".into(),
            )));
            return;
        }
        match action {
            LocalBackupAction::Status => unreachable!(),
            LocalBackupAction::Disable => {
                let mut next = Schedule::default();
                next.status.path = self.local_backup.status.path.clone();
                next.status.created_at = self.local_backup.status.created_at;
                let result = next
                    .save(&self.state_store, self.current_webdav_unix_secs())
                    .map(|()| {
                        self.local_backup = next;
                        self.local_backup.status.clone()
                    });
                let _ = reply.send(result);
            }
            LocalBackupAction::Enable {
                minutes,
                passphrase,
            } => {
                if !(1..=43200).contains(&minutes) {
                    let _ = reply.send(Err(CoreError::InvalidInput(
                        "invalid backup interval".into(),
                    )));
                    return;
                }
                let mut next = self.local_backup.clone();
                if let Some(secret) = passphrase {
                    match LocalBackupCredential::protect(&secret) {
                        Ok(credential) => next.credential = Some(credential),
                        Err(err) => {
                            let _ = reply.send(Err(err.into()));
                            return;
                        }
                    }
                }
                next.status.minutes = Some(minutes);
                self.start_local_backup(Some(next), Request::Manual(reply));
            }
            LocalBackupAction::Run => self.start_local_backup(None, Request::Manual(reply)),
        }
    }
    pub(super) async fn protect_edit(&mut self, edit: Edit) {
        if self.local_backup.status.minutes.is_none() {
            edit.apply(self).await;
        } else if self.backup_busy() {
            edit.reject(CoreError::InvalidInput(
                "backup or restore already running".into(),
            ));
        } else {
            self.start_local_backup(None, Request::Checkpoint(edit));
        }
    }

    fn start_local_backup(&mut self, proposed: Option<Schedule>, request: Request) {
        let Some(credential) = proposed
            .as_ref()
            .unwrap_or(&self.local_backup)
            .credential
            .clone()
        else {
            let error = CoreError::InvalidInput("backup passphrase required".into());
            match request {
                Request::Checkpoint(edit) => edit.reject(error),
                Request::Manual(reply) => {
                    let _ = reply.send(Err(error));
                }
                Request::Scheduled => tracing::warn!("missing automatic backup credential"),
            }
            return;
        };
        let manager = self.config_manager.clone();
        let tx = self.internal_tx.clone();
        let writes = manager.syncable_writes();
        let mut proposed = proposed;
        if let Some(next) = &mut proposed {
            next.observed_writes = writes;
        } else {
            self.local_backup.observed_writes = writes;
        }
        self.local_backup.status.running = true;
        tokio::spawn(async move {
            let outcome = tokio::task::spawn_blocking(move || {
                let secret = credential.resolve()?;
                create_local_auto_backup(&manager, &secret).map_err(CoreError::from)
            })
            .await
            .unwrap_or(Err(CoreError::ChannelClosed));
            let _ = tx.send(InternalEvent::LocalBackupDone(Box::new(Completed {
                proposed,
                outcome,
                request,
                writes,
            })));
        });
    }
    pub(super) async fn finish_local_backup(&mut self, done: Completed) {
        let Completed {
            proposed,
            outcome,
            request,
            writes,
        } = done;
        self.local_backup.status.running = false;
        let now = self.current_webdav_unix_secs();
        let changing = proposed.is_some();
        let mut next = proposed.unwrap_or_else(|| self.local_backup.clone());
        next.complete(now, &outcome);
        let result = if changing && outcome.is_err() {
            outcome.map(|_| self.local_backup.status.clone())
        } else {
            let saved = next.save(&self.state_store, now);
            if saved.is_ok() || !changing {
                self.local_backup = next;
            }
            saved.and(outcome).map(|_| self.local_backup.status.clone())
        };
        match request {
            Request::Manual(reply) => {
                let _ = reply.send(result);
            }
            Request::Scheduled => {
                if result.is_err() {
                    tracing::warn!("automatic local backup failed");
                }
            }
            Request::Checkpoint(edit) => match result {
                Err(error) => edit.reject(error),
                Ok(_) if writes != self.config_manager.syncable_writes() => edit.reject(
                    CoreError::InvalidInput("configuration changed during backup".into()),
                ),
                Ok(_) => edit.apply(self).await,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_during_backup_survive_and_never_bypass_backoff() {
        let mut plan = Schedule::default();
        assert!(!plan.observe_edits(1, 100));
        plan.status.minutes = Some(60);
        plan.status.next_check = Some(3700);
        plan.status.running = true;
        assert!(!plan.observe_edits(2, 101));
        plan.status.running = false;
        assert!(plan.observe_edits(2, 102));
        assert!(!plan.observe_edits(3, 110));
        assert_eq!(plan.status.next_check, Some(132));
        plan.failures = 1;
        plan.status.next_check = Some(192);
        assert!(!plan.observe_edits(4, 133));
        assert_eq!(plan.status.next_check, Some(192));
    }
}
