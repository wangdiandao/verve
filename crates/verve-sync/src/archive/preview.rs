//! Read-only restore planning and crash recovery for encrypted backups.

use super::*;
use crate::{LocalSafetySnapshot, LocalSafetySnapshotKind};

/// A profile-level comparison. Only display names and counts are exposed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestoreChanges {
    /// New profile names in archive order.
    pub added: Vec<String>,
    /// Profiles with changed metadata, YAML or per-profile overrides.
    pub replaced: Vec<String>,
    /// Profiles absent from the restored configuration.
    pub removed: Vec<String>,
    /// Number of added, changed or removed files in overrides/.
    pub overrides: usize,
    /// Number of orphan profile files that will be removed.
    pub orphaned: usize,
    /// Restored active profile, if any.
    pub active: Option<String>,
    /// Whether the syncable settings will change.
    pub settings_changed: bool,
}

/// The archive is consumed at commit. Plaintext intentionally implements neither Clone nor Debug.
pub struct PreparedRestore {
    archive: ValidatedEncryptedArchive,
    base: String,
    changes: RestoreChanges,
}

type Files = BTreeMap<String, Vec<u8>>;

// Restoration prunes unreferenced files too. Include them in the confirmation guard even
// though a regular backup only exports files referenced by the configuration.
fn read_base(manager: &ConfigManager) -> Result<Files, SyncError> {
    let mut files = Files::new();
    // Only permit changes that the safety snapshot reader can undo.
    let mut total_entries = 1;
    let mut total_bytes = match std::fs::symlink_metadata(manager.settings_path()) {
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_UNCOMPRESSED_TOTAL_BYTES {
                return Err(SyncError::InvalidArchive(
                    "cannot snapshot settings.toml".into(),
                ));
            }
            let bytes = std::fs::read(manager.settings_path())?;
            let size = bytes.len() as u64;
            files.insert("settings.toml".into(), bytes);
            size
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            SyncableConfig::default().to_toml_string()?.len() as u64
        }
        Err(e) => return Err(e.into()),
    };
    for (dir, prefix) in [
        (manager.profiles_dir(), "profiles"),
        (manager.overrides_dir(), "overrides"),
    ] {
        for (name, bytes) in crate::safety_snapshot::read_snapshot_subdir(
            &dir,
            &mut total_entries,
            &mut total_bytes,
            |name| {
                if prefix == "profiles" {
                    manager.profile_path(name).map(|_| ())
                } else {
                    manager.override_path(name).map(|_| ())
                }
            },
        )? {
            files.insert(format!("{prefix}/{name}"), bytes);
        }
    }
    Ok(files)
}

fn compare(
    current: &Files,
    archive: &ValidatedEncryptedArchive,
) -> Result<RestoreChanges, SyncError> {
    let old = match current.get("settings.toml") {
        None => SyncableConfig::default(),
        Some(bytes) => SyncableConfig::from_toml_str(as_text(bytes)?)?,
    };
    let new = &archive.restored;
    let by_id: BTreeMap<_, _> = old
        .profiles
        .iter()
        .map(|entry| (&entry.id, entry))
        .collect();
    let mut changes = RestoreChanges {
        settings_changed: old != *new,
        ..Default::default()
    };
    let mut ids = BTreeSet::new();
    for entry in &new.profiles {
        ids.insert(&entry.id);
        if new.active_profile_id.as_ref() == Some(&entry.id) {
            changes.active = Some(entry.name.clone());
        }
        match by_id.get(&entry.id) {
            None => changes.added.push(entry.name.clone()),
            Some(previous) => {
                let changed = *previous != entry
                    || current.get(&format!("profiles/{}", entry.file_name))
                        != archive.profiles.get(&entry.file_name)
                    || [
                        entry.merge_file_name.as_ref(),
                        entry.script_file_name.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|name| {
                        current.get(&format!("overrides/{name}")) != archive.overrides.get(name)
                    });
                if changed {
                    changes.replaced.push(entry.name.clone());
                }
            }
        }
    }
    let mut registered = BTreeSet::new();
    for entry in &old.profiles {
        registered.insert(entry.file_name.as_str());
        if !ids.contains(&entry.id) {
            changes.removed.push(entry.name.clone());
        }
    }
    for (path, bytes) in current {
        if let Some(name) = path.strip_prefix("overrides/") {
            if archive.overrides.get(name) != Some(bytes) {
                changes.overrides += 1;
            }
        } else if let Some(name) = path.strip_prefix("profiles/")
            && !registered.contains(name)
            && !archive.profiles.contains_key(name)
        {
            changes.orphaned += 1;
        }
    }
    changes.overrides += archive
        .overrides
        .keys()
        .filter(|name| !current.contains_key(&format!("overrides/{name}")))
        .count();
    Ok(changes)
}

fn as_text(bytes: &[u8]) -> Result<&str, SyncError> {
    std::str::from_utf8(bytes)
        .map_err(|_| SyncError::InvalidArchive("configuration text must be UTF-8".into()))
}

impl PreparedRestore {
    /// Read a size-limited local backup without modifying the destination.
    pub fn from_file(
        manager: &ConfigManager,
        path: &Path,
        passphrase: &str,
    ) -> Result<Self, SyncError> {
        Self::from_bytes(manager, &read_encrypted_archive_file(path)?, passphrase)
    }

    /// Validate the downloaded backup and compare it with the current destination.
    pub fn from_bytes(
        manager: &ConfigManager,
        bytes: &[u8],
        passphrase: &str,
    ) -> Result<Self, SyncError> {
        let archive = decode_and_validate_encrypted_archive(manager, bytes, passphrase)?;
        let files = read_base(manager)?;
        let changes = compare(&files, &archive)?;
        Ok(Self {
            archive,
            changes,
            base: fingerprint_syncable_files(&files),
        })
    }

    /// Credential-free comparison for review.
    pub fn changes(&self) -> &RestoreChanges {
        &self.changes
    }

    /// Migrated settings used for preflight compilation.
    pub fn settings(&self) -> &SyncableConfig {
        &self.archive.restored
    }

    /// Read a validated profile from memory.
    pub fn profile(&self, name: &str) -> Result<&str, SyncError> {
        as_text(
            self.archive
                .profiles
                .get(name)
                .ok_or_else(|| SyncError::InvalidArchive("missing profile".into()))?,
        )
    }

    /// Read a profile or global override from memory.
    pub fn override_text(&self, name: &str) -> Result<Option<&str>, SyncError> {
        self.archive
            .overrides
            .get(name)
            .map(|bytes| as_text(bytes))
            .transpose()
    }

    /// Check the whole on-disk destination immediately before committing the reviewed archive.
    pub fn commit(
        self,
        manager: &ConfigManager,
    ) -> Result<(SyncableConfig, LocalSafetySnapshot), SyncError> {
        if manager.is_read_only(SchemaDomain::Syncable)
            || self.base != fingerprint_syncable_files(&read_base(manager)?)
        {
            return Err(SyncError::StaleRestore);
        }
        commit_with_safety_snapshot(manager, self.archive)
    }
}

pub(super) const JOURNAL: &str = "restore.pending";

/// Restore the last complete safety snapshot after an interrupted file transaction.
/// A failed recovery keeps the marker for another attempt on the next startup.
pub fn recover_interrupted_restore(manager: &ConfigManager) -> Result<bool, SyncError> {
    let path = manager.backups_dir().join(JOURNAL);
    let id = match std::fs::read_to_string(&path) {
        Ok(id) => id,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !matches!(
        crate::classify_local_safety_snapshot_id(&id),
        Some((LocalSafetySnapshotKind::PreRestore, _, _))
    ) {
        return Err(SyncError::InvalidConfig("invalid restore marker".into()));
    }
    crate::restore_local_safety_snapshot(manager, &id)?;
    std::fs::remove_file(path)?;
    Ok(true)
}
