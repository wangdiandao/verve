//! One restore marker shared by encrypted backup rollback and explicit snapshot replay.

use std::collections::BTreeMap;
use verve_config::{ConfigManager, atomic_write_str};

use super::{LocalSafetySnapshotKind, parse_local_safety_snapshot_id, restore_snapshot};
use crate::{
    SyncError,
    archive::{RestoreFailure, fingerprint_syncable_files},
    sha256_hex,
};

pub(crate) const JOURNAL: &str = "restore.pending";

pub(super) enum Intent<'a> {
    Plain,
    Start(&'a str),
    Replay(Option<&'a str>),
}

type Files = BTreeMap<String, Vec<u8>>;

fn fingerprint(settings: &str, profiles: &Files, overrides: &Files) -> String {
    let settings = sha256_hex(settings.as_bytes());
    let profiles = fingerprint_syncable_files(profiles);
    let overrides = fingerprint_syncable_files(overrides);
    sha256_hex(format!("{settings}:{profiles}:{overrides}").as_bytes())
}

impl Intent<'_> {
    pub(super) fn commit(
        self,
        manager: &ConfigManager,
        settings: &str,
        profiles: &Files,
        overrides: &Files,
        apply: impl FnOnce() -> Result<(), RestoreFailure>,
    ) -> Result<(), SyncError> {
        let path = manager.backups_dir().join(JOURNAL);
        if let Self::Replay(expected) = self {
            if expected.is_some_and(|hash| hash != fingerprint(settings, profiles, overrides)) {
                return Err(SyncError::InvalidArchive(
                    "pending safety snapshot changed".into(),
                ));
            }
            apply()?;
            std::fs::remove_file(path)?;
            return Ok(());
        }
        if path.try_exists()? {
            return Err(SyncError::InvalidConfig(
                "pending restore requires recovery".into(),
            ));
        }
        let Self::Start(id) = self else {
            return apply().map_err(SyncError::from);
        };
        let hash = fingerprint(settings, profiles, overrides);
        atomic_write_str(&path, &format!("snapshot:{id}:{hash}"))?;
        let result = apply();
        if !matches!(result, Err(RestoreFailure::Incomplete(_))) {
            std::fs::remove_file(path)?;
        }
        result.map_err(SyncError::from)
    }
}

fn pending(manager: &ConfigManager) -> Result<Option<(String, Option<String>)>, SyncError> {
    let value = match std::fs::read_to_string(manager.backups_dir().join(JOURNAL)) {
        Ok(value) => value,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let invalid = || SyncError::InvalidConfig("invalid restore marker".into());
    let (id, digest) = if let Some(target) = value.strip_prefix("snapshot:") {
        let (id, hash) = target.split_once(':').ok_or_else(invalid)?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        (id, Some(hash.to_owned()))
    } else {
        // Existing encrypted restore markers contain just the pre-restore ID.
        (value.as_str(), None)
    };
    let parsed = parse_local_safety_snapshot_id(id).ok_or_else(invalid)?;
    if digest.is_none() && parsed.kind != LocalSafetySnapshotKind::PreRestore {
        return Err(invalid());
    }
    Ok(Some((id.to_owned(), digest)))
}

pub(super) fn pending_snapshot(manager: &ConfigManager) -> Result<Option<String>, SyncError> {
    Ok(pending(manager)?.map(|(id, _)| id))
}

/// Recover the complete syncable domain before loading settings. A failed replay
/// keeps the marker for another attempt on the next startup.
pub fn recover_interrupted_restore(manager: &ConfigManager) -> Result<bool, SyncError> {
    let Some((id, digest)) = pending(manager)? else {
        return Ok(false);
    };
    restore_snapshot(
        manager,
        &manager.backups_dir().join(id),
        Intent::Replay(digest.as_deref()),
    )?;
    Ok(true)
}
