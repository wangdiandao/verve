//! Thread-safe in-memory [`BackupBackend`] for deterministic unit and integration tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::{BackupBackend, BackupMeta, SyncError, validate_snapshot_id};

type SnapshotMap = BTreeMap<String, (BackupMeta, Vec<u8>)>;

/// In-memory [`BackupBackend`] storing snapshots in a synchronized map.
#[derive(Debug, Clone, Default)]
pub struct InMemoryBackupBackend {
    snapshots: Arc<Mutex<SnapshotMap>>,
}

impl InMemoryBackupBackend {
    /// Creates an empty [`InMemoryBackupBackend`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of stored snapshots.
    pub fn len(&self) -> usize {
        self.snapshots
            .lock()
            .expect("in-memory backup lock poisoned")
            .len()
    }

    /// Returns `true` when no snapshots are stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl BackupBackend for InMemoryBackupBackend {
    async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
        let guard = self
            .snapshots
            .lock()
            .expect("in-memory backup lock poisoned");
        let mut items: Vec<BackupMeta> = guard.values().map(|(meta, _)| meta.clone()).collect();
        items.sort_by(|a, b| {
            b.created_at_unix_secs
                .cmp(&a.created_at_unix_secs)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(items)
    }

    async fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> Result<(), SyncError> {
        validate_snapshot_id(&meta.id)?;
        let mut guard = self
            .snapshots
            .lock()
            .expect("in-memory backup lock poisoned");
        guard.insert(meta.id.clone(), (meta.clone(), archive.to_vec()));
        Ok(())
    }

    async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
        validate_snapshot_id(id)?;
        let guard = self
            .snapshots
            .lock()
            .expect("in-memory backup lock poisoned");
        guard
            .get(id)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| SyncError::NotFound(id.to_owned()))
    }

    async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
        validate_snapshot_id(id)?;
        let mut guard = self
            .snapshots
            .lock()
            .expect("in-memory backup lock poisoned");
        guard
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| SyncError::NotFound(id.to_owned()))
    }
}
