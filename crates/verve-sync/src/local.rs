//! Local filesystem directory [`BackupBackend`] storing encrypted `.verve-backup`
//! archives alongside `.meta.json` sidecar descriptors via atomic writes.

use std::fmt::Write as _;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use verve_config::{atomic_write_bytes, atomic_write_str};

use crate::{BackupBackend, BackupMeta, SyncError, sha256_hex, validate_snapshot_id};

const ARCHIVE_EXT: &str = ".verve-backup";
const META_EXT: &str = ".meta.json";

async fn run_blocking<F, R>(f: F) -> Result<R, SyncError>
where
    F: FnOnce() -> Result<R, SyncError> + Send + 'static,
    R: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|err| SyncError::Backend(format!("local backup I/O worker failed: {err}")))?
    } else {
        f()
    }
}

/// Local directory backup store implementing [`BackupBackend`].
#[derive(Debug, Clone)]
pub struct LocalDirectoryBackend {
    root: PathBuf,
}

impl LocalDirectoryBackend {
    /// Creates a [`LocalDirectoryBackend`] rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Returns the local directory path where encrypted archives are stored.
    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    fn archive_path(&self, id: &str) -> Result<PathBuf, SyncError> {
        validate_snapshot_id(id)?;
        Ok(self.root.join(format!("{id}{ARCHIVE_EXT}")))
    }

    fn meta_path(&self, id: &str) -> Result<PathBuf, SyncError> {
        validate_snapshot_id(id)?;
        Ok(self.root.join(format!("{id}{META_EXT}")))
    }
}

impl BackupBackend for LocalDirectoryBackend {
    async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
        let root = self.root.clone();
        run_blocking(move || {
            if !root.exists() {
                return Ok(Vec::new());
            }

            let mut snapshots = Vec::new();
            for entry in std::fs::read_dir(&root)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Some(id) = name.strip_suffix(ARCHIVE_EXT) else {
                    continue;
                };
                if validate_snapshot_id(id).is_err() {
                    continue;
                }

                let meta_path = root.join(format!("{id}{META_EXT}"));
                let meta = match std::fs::read_to_string(&meta_path) {
                    Ok(raw) => serde_json::from_str::<BackupMeta>(&raw).ok(),
                    Err(_) => None,
                };

                let meta = match meta {
                    Some(parsed) => parsed,
                    None => {
                        let (size_bytes, checksum_sha256) = stream_sha256_file(&path)?;
                        let modified_secs = entry
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        BackupMeta {
                            id: id.to_owned(),
                            created_at_unix_secs: modified_secs,
                            size_bytes,
                            checksum_sha256,
                        }
                    }
                };
                snapshots.push(meta);
            }

            snapshots.sort_by(|a, b| {
                b.created_at_unix_secs
                    .cmp(&a.created_at_unix_secs)
                    .then_with(|| b.id.cmp(&a.id))
            });
            Ok(snapshots)
        })
        .await
    }

    async fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> Result<(), SyncError> {
        let root = self.root.clone();
        let archive_path = self.archive_path(&meta.id)?;
        let meta_path = self.meta_path(&meta.id)?;
        let archive_bytes = archive.to_vec();
        let meta_json = serde_json::to_string_pretty(meta).map_err(|err| {
            SyncError::Backend(format!("failed to serialize snapshot metadata: {err}"))
        })?;

        run_blocking(move || {
            std::fs::create_dir_all(&root)?;
            atomic_write_bytes(&archive_path, &archive_bytes)?;
            atomic_write_str(&meta_path, &meta_json)?;
            Ok(())
        })
        .await
    }

    async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
        let id_owned = id.to_owned();
        let archive_path = self.archive_path(id)?;
        let meta_path = self.meta_path(id)?;

        run_blocking(move || {
            let bytes = match std::fs::read(&archive_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Err(SyncError::NotFound(id_owned));
                }
                Err(err) => return Err(SyncError::Io(err)),
            };

            if let Ok(raw) = std::fs::read_to_string(&meta_path)
                && let Ok(meta) = serde_json::from_str::<BackupMeta>(&raw)
                && !meta.checksum_sha256.is_empty()
            {
                let actual = sha256_hex(&bytes);
                if !actual.eq_ignore_ascii_case(&meta.checksum_sha256) {
                    return Err(SyncError::InvalidPassphraseOrCorrupt(format!(
                        "checksum mismatch for snapshot `{id_owned}`"
                    )));
                }
            }

            Ok(bytes)
        })
        .await
    }

    async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
        let id_owned = id.to_owned();
        let archive_path = self.archive_path(id)?;
        let meta_path = self.meta_path(id)?;

        run_blocking(move || {
            match std::fs::remove_file(&archive_path) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    return Err(SyncError::NotFound(id_owned));
                }
                Err(err) => return Err(SyncError::Io(err)),
            }

            if let Err(err) = std::fs::remove_file(&meta_path)
                && err.kind() != ErrorKind::NotFound
            {
                return Err(SyncError::Io(err));
            }

            Ok(())
        })
        .await
    }
}

fn stream_sha256_file(path: &Path) -> Result<(u64, String), SyncError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok((total, hex))
}
