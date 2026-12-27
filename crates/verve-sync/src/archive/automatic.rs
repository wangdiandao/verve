//! Single-writer local schedule. Rotation only considers entries from our private index.
use super::*;
use std::{fs, io::ErrorKind, path::PathBuf};

const INDEX: &str = "index-v1.json";

/// Verified recovery point returned to the local scheduler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAutoBackup {
    /// Encrypted archive usable with the normal restore flow.
    pub path: PathBuf,
    /// Original archive timestamp, unchanged on a deduplicated run.
    pub created_at_unix_secs: u64,
    /// Whether new encrypted content was written.
    pub created: bool,
}

/// Create a local recovery point or reuse the most recent matching archive.
/// Run on a blocking worker, serialized with restore and other automatic backups.
pub fn create_local_auto_backup(
    manager: &ConfigManager,
    passphrase: &str,
) -> Result<LocalAutoBackup, SyncError> {
    create(
        manager,
        passphrase,
        ArchiveKdfParams::default(),
        now_unix_secs(),
    )
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn invalid() -> SyncError {
    SyncError::InvalidArchive("invalid local automatic backup index or directory".into())
}

fn directory(path: &Path) -> Result<(), SyncError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if meta.is_dir() && !linked(&meta) {
                Ok(())
            } else {
                Err(invalid())
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn index(path: &Path) -> Result<Vec<BackupMeta>, SyncError> {
    let info = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    if !info.is_file() || linked(&info) || info.len() > 16384 {
        return Err(invalid());
    }
    let entries: Vec<BackupMeta> =
        serde_json::from_slice(&fs::read(path)?).map_err(|_| invalid())?;
    let mut seen = BTreeSet::new();
    if entries.len() > KEEP_AUTO_SNAPSHOTS
        || entries.iter().any(|m| {
            let hash = &m.checksum_sha256;
            hash.len() != 64
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || m.id
                    != format!(
                        "verve-backup-{}-{}{}",
                        m.created_at_unix_secs,
                        &hash[..8],
                        AUTO_SNAPSHOT_SUFFIX
                    )
                || !seen.insert(&m.id)
        })
    {
        return Err(invalid());
    }
    Ok(entries)
}

fn path_for(dir: &Path, meta: &BackupMeta) -> PathBuf {
    dir.join(format!("{}.verve-backup", meta.id))
}

fn matching_bytes(path: &Path, meta: &BackupMeta) -> Result<Option<Vec<u8>>, SyncError> {
    let info = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !info.is_file()
        || linked(&info)
        || info.len() != meta.size_bytes
        || info.len() > MAX_ENCRYPTED_ARCHIVE_FILE_BYTES
    {
        return Ok(None);
    }
    let bytes = read_encrypted_archive_file(path)?;
    Ok((sha256_hex(&bytes) == meta.checksum_sha256).then_some(bytes))
}

fn verified_fingerprint(
    manager: &ConfigManager,
    bytes: &[u8],
    passphrase: &str,
) -> Result<String, SyncError> {
    let archive = decode_and_validate_encrypted_archive(manager, bytes, passphrase)?;
    let mut files = BTreeMap::new();
    files.insert(
        "settings.toml".into(),
        archive.restored.to_toml_string()?.into_bytes(),
    );
    for (prefix, entries) in [
        ("profiles", archive.profiles),
        ("overrides", archive.overrides),
    ] {
        for (name, bytes) in entries {
            files.insert(format!("{prefix}/{name}"), bytes);
        }
    }
    Ok(fingerprint_syncable_files(&files))
}

fn create(
    manager: &ConfigManager,
    passphrase: &str,
    params: ArchiveKdfParams,
    now: u64,
) -> Result<LocalAutoBackup, SyncError> {
    if passphrase.is_empty() {
        return Err(SyncError::InvalidConfig("empty backup passphrase".into()));
    }
    let parent = manager.backups_dir();
    directory(&parent)?;
    let dir = parent.join("automatic");
    directory(&dir)?;
    let manifest = dir.join(INDEX);
    let mut entries = index(&manifest)?;
    let files = collect_syncable_files(manager)?;
    let current = fingerprint_syncable_files(&files);
    for meta in entries.iter().rev() {
        let path = path_for(&dir, meta);
        let Some(bytes) = matching_bytes(&path, meta)? else {
            continue;
        };
        if verified_fingerprint(manager, &bytes, passphrase)? == current {
            return Ok(LocalAutoBackup {
                path,
                created_at_unix_secs: meta.created_at_unix_secs,
                created: false,
            });
        }
        break;
    }
    let (bytes, meta) = pack_archive(&files, passphrase, params, true, Some(now))?;
    if meta.size_bytes > MAX_ENCRYPTED_ARCHIVE_FILE_BYTES
        || verified_fingerprint(manager, &bytes, passphrase)? != current
    {
        return Err(SyncError::InvalidArchive(
            "automatic backup validation failed".into(),
        ));
    }
    let path = path_for(&dir, &meta);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
        Ok(_) => return Err(SyncError::Backend("automatic backup name collision".into())),
    }
    atomic_write_bytes(&path, &bytes)?;
    if matching_bytes(&path, &meta)?.is_none() {
        return Err(invalid());
    }
    entries.push(meta);
    let old = (entries.len() > KEEP_AUTO_SNAPSHOTS).then(|| entries.remove(0));
    let json = serde_json::to_vec(&entries).map_err(|_| invalid())?;
    atomic_write_bytes(&manifest, &json)?;
    if let Some(old) = old {
        let obsolete = path_for(&dir, &old);
        if matching_bytes(&obsolete, &old)?.is_some() {
            fs::remove_file(obsolete)?;
        }
    }
    Ok(LocalAutoBackup {
        path,
        created_at_unix_secs: now,
        created: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backup(manager: &ConfigManager, now: u64) -> LocalAutoBackup {
        create(
            manager,
            "test-pass",
            ArchiveKdfParams::fast_for_tests(),
            now,
        )
        .unwrap()
    }
    fn change(manager: &ConfigManager, port: u16) {
        let settings = SyncableConfig {
            mixed_port: port,
            ..Default::default()
        };
        manager.save_syncable(&settings).unwrap();
    }

    #[test]
    fn dedup_requires_current_passphrase_and_restores_only_syncable_files() {
        let root = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(root.path()).unwrap();
        change(&manager, 8001);
        let first = backup(&manager, 110);
        assert!(first.created);
        for dest in [&first.path, &first.path.parent().unwrap().join(INDEX)] {
            assert!(
                crate::archive::export_encrypted_archive_to_file(&manager, "manual", dest).is_err()
            );
        }
        fs::write(root.path().join("usage.db"), b"usage").unwrap();
        fs::write(manager.local_path(), b"schema_version = 1\n").unwrap();
        let reused = backup(&manager, 150);
        assert!(!reused.created);
        assert_eq!(reused.path, first.path);
        assert_eq!(reused.created_at_unix_secs, 110);
        change(&manager, 8002);
        assert!(matches!(
            create_local_auto_backup(&manager, "wrong"),
            Err(SyncError::InvalidPassphraseOrCorrupt(_))
        ));
        assert_eq!(
            index(&first.path.parent().unwrap().join(INDEX))
                .unwrap()
                .len(),
            1
        );
        let second = backup(&manager, 100);
        assert!(second.created);
        assert_eq!(backup(&manager, 100).path, second.path);
        let dest = tempfile::tempdir().unwrap();
        let other = ConfigManager::open(dest.path()).unwrap();
        restore_encrypted_archive_from_file(&other, "test-pass", &first.path).unwrap();
        assert_eq!(other.load_syncable().unwrap().mixed_port, 8001);
        restore_encrypted_archive_from_file(&other, "test-pass", &second.path).unwrap();
        assert_eq!(other.load_syncable().unwrap().mixed_port, 8002);
        assert!(!dest.path().join("usage.db").exists());
        assert!(!other.local_path().exists());
    }

    #[test]
    fn rotation_keeps_unregistered_and_changed_files() {
        let root = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(root.path()).unwrap();
        let first = backup(&manager, 1);
        let dir = first.path.parent().unwrap();
        let manual = dir.join("verve-backup-1-12345678-auto.verve-backup");
        fs::write(&manual, b"manual").unwrap();
        fs::write(&first.path, b"damaged").unwrap();
        let second = backup(&manager, 1);
        assert!(second.created);
        for i in 0..KEEP_AUTO_SNAPSHOTS {
            change(&manager, 8100 + i as u16);
            backup(&manager, 1);
        }
        assert_eq!(fs::read(manual).unwrap(), b"manual");
        assert_eq!(fs::read(&first.path).unwrap(), b"damaged");
        assert!(!second.path.exists());
        let entries = index(&dir.join(INDEX)).unwrap();
        assert_eq!(entries.len(), KEEP_AUTO_SNAPSHOTS);
        for meta in entries {
            assert!(
                matching_bytes(&path_for(dir, &meta), &meta)
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn malformed_index_and_missing_references_leave_recovery_point_intact() {
        let root = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(root.path()).unwrap();
        let first = backup(&manager, 10);
        let path = first.path.parent().unwrap().join(INDEX);
        let original = fs::read(&path).unwrap();
        let settings = SyncableConfig {
            profiles: vec![verve_config::ProfileEntry {
                id: "test".into(),
                name: "test".into(),
                source: verve_config::ProfileSource::Local,
                file_name: "missing.yaml".into(),
                merge_file_name: None,
                script_file_name: None,
            }],
            ..Default::default()
        };
        manager.save_syncable(&settings).unwrap();
        assert!(
            create(
                &manager,
                "test-pass",
                ArchiveKdfParams::fast_for_tests(),
                11
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(&path, b"not-json").unwrap();
        assert!(create_local_auto_backup(&manager, "test-pass").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"not-json");
        restore_encrypted_archive_from_file(&manager, "test-pass", &first.path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn linked_output_folder_cannot_redirect_writes() {
        let root = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(root.path()).unwrap();
        let other = tempfile::tempdir().unwrap();
        directory(&manager.backups_dir()).unwrap();
        std::os::unix::fs::symlink(other.path(), manager.backups_dir().join("automatic")).unwrap();
        assert!(create_local_auto_backup(&manager, "test-pass").is_err());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
