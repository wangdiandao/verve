//! Local plain-directory safety snapshots (`backups/pre-restore-*` and `backups/import-*`).
//!
//! Safety snapshots capture the syncable configuration domain (`settings.toml`, `profiles/`,
//! `overrides/`) before destructive restore or multi-client migration operations, keep at most
//! [`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND`] newest snapshots per category without ever touching
//! manual backups, and restore atomically through `archive::apply_restore_files_and_commit`.

mod journal;
use journal::Intent;
pub(crate) use journal::JOURNAL;
pub use journal::recover_interrupted_restore;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use verve_config::{ConfigManager, SchemaDomain, SyncableConfig, atomic_write_str};

use crate::SyncError;
use crate::archive::{
    MAX_ARCHIVE_ENTRIES, MAX_UNCOMPRESSED_TOTAL_BYTES, apply_restore_files_and_commit,
};

/// Maximum number of automatic local safety snapshots retained per [`LocalSafetySnapshotKind`].
pub const KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND: usize = 5;

/// Directory name prefix for automatic snapshots taken before encrypted archive / WebDAV restore.
pub const PRE_RESTORE_SNAPSHOT_PREFIX: &str = "pre-restore-";

/// Directory name prefix for automatic snapshots taken before multi-client migration import.
pub const IMPORT_SNAPSHOT_PREFIX: &str = "import-";

/// Category of automatic local safety snapshot stored under `backups/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalSafetySnapshotKind {
    /// Snapshot created automatically right before a local or WebDAV backup restore.
    PreRestore,
    /// Snapshot created automatically right before applying a multi-client migration import.
    Import,
}

/// Metadata describing an automatic local safety snapshot directory under `backups/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSafetySnapshot {
    /// Single-segment directory name under `backups/` (e.g. `pre-restore-1700000000`).
    pub id: String,
    /// Snapshot category (`pre_restore` or `import`).
    pub kind: LocalSafetySnapshotKind,
    /// Creation timestamp in Unix epoch seconds.
    pub created_at_unix_secs: u64,
    /// Source client slug for [`LocalSafetySnapshotKind::Import`] snapshots (e.g. `clash-verge-rev`).
    #[serde(default)]
    pub source_tag: Option<String>,
    /// Number of regular profile files stored in the snapshot's `profiles/` directory.
    pub profile_count: usize,
    /// Number of regular override files stored in the snapshot's `overrides/` directory.
    pub override_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSafetySnapshotId {
    kind: LocalSafetySnapshotKind,
    created_at_unix_secs: u64,
    collision_suffix: u32,
    source_tag: Option<String>,
}

fn is_valid_import_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && slug.bytes().any(|b| b.is_ascii_lowercase())
        && !slug.starts_with('-')
        && !slug.ends_with('-')
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse_local_safety_snapshot_id(id: &str) -> Option<ParsedSafetySnapshotId> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return None;
    }

    if let Some(rest) = id.strip_prefix(PRE_RESTORE_SNAPSHOT_PREFIX) {
        if is_ascii_digits(rest) {
            let ts = rest.parse::<u64>().ok()?;
            return Some(ParsedSafetySnapshotId {
                kind: LocalSafetySnapshotKind::PreRestore,
                created_at_unix_secs: ts,
                collision_suffix: 0,
                source_tag: None,
            });
        }
        let (ts_str, suffix_str) = rest.rsplit_once('-')?;
        if is_ascii_digits(ts_str) && is_ascii_digits(suffix_str) {
            let ts = ts_str.parse::<u64>().ok()?;
            let suffix = suffix_str.parse::<u32>().ok()?;
            if suffix == 0 {
                return None;
            }
            return Some(ParsedSafetySnapshotId {
                kind: LocalSafetySnapshotKind::PreRestore,
                created_at_unix_secs: ts,
                collision_suffix: suffix,
                source_tag: None,
            });
        }
        return None;
    }

    if let Some(rest) = id.strip_prefix(IMPORT_SNAPSHOT_PREFIX) {
        let (head, last) = rest.rsplit_once('-')?;
        if !is_ascii_digits(last) {
            return None;
        }
        if let Some((slug, ts_str)) = head.rsplit_once('-')
            && is_ascii_digits(ts_str)
            && is_valid_import_slug(slug)
        {
            let ts = ts_str.parse::<u64>().ok()?;
            let suffix = last.parse::<u32>().ok()?;
            if suffix == 0 {
                return None;
            }
            return Some(ParsedSafetySnapshotId {
                kind: LocalSafetySnapshotKind::Import,
                created_at_unix_secs: ts,
                collision_suffix: suffix,
                source_tag: Some(slug.to_owned()),
            });
        }
        if is_valid_import_slug(head) {
            let ts = last.parse::<u64>().ok()?;
            return Some(ParsedSafetySnapshotId {
                kind: LocalSafetySnapshotKind::Import,
                created_at_unix_secs: ts,
                collision_suffix: 0,
                source_tag: Some(head.to_owned()),
            });
        }
        return None;
    }

    None
}

/// Classifies a directory name under `backups/` if it is a Verve-managed automatic safety snapshot.
///
/// Returns `None` for manual backups, arbitrary folders, and non-matching names.
#[must_use]
pub fn classify_local_safety_snapshot_id(
    id: &str,
) -> Option<(LocalSafetySnapshotKind, u64, Option<String>)> {
    let parsed = parse_local_safety_snapshot_id(id)?;
    Some((parsed.kind, parsed.created_at_unix_secs, parsed.source_tag))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Creates a plain-directory safety snapshot of `manager`'s syncable domain (`settings.toml`,
/// `profiles/`, `overrides/`) under `backups/` and prunes older snapshots of the same `kind`
/// beyond [`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND`].
///
/// Manual backups and snapshots of the other [`LocalSafetySnapshotKind`] are never modified.
pub fn create_local_safety_snapshot(
    manager: &ConfigManager,
    kind: LocalSafetySnapshotKind,
    source_tag: Option<&str>,
) -> Result<LocalSafetySnapshot, SyncError> {
    create_local_safety_snapshot_at(manager, kind, source_tag, now_unix_secs())
}

/// Creates a plain-directory safety snapshot with an explicit `created_at_unix_secs` timestamp
/// and prunes older snapshots of the same `kind` beyond [`KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND`].
pub fn create_local_safety_snapshot_at(
    manager: &ConfigManager,
    kind: LocalSafetySnapshotKind,
    source_tag: Option<&str>,
    created_at_unix_secs: u64,
) -> Result<LocalSafetySnapshot, SyncError> {
    let base_prefix = match kind {
        LocalSafetySnapshotKind::PreRestore => {
            if source_tag.is_some() {
                return Err(SyncError::InvalidConfig(
                    "pre-restore safety snapshots do not accept a source_tag".into(),
                ));
            }
            format!("{PRE_RESTORE_SNAPSHOT_PREFIX}{created_at_unix_secs}")
        }
        LocalSafetySnapshotKind::Import => {
            let slug = source_tag.ok_or_else(|| {
                SyncError::InvalidConfig("import safety snapshots require a source_tag".into())
            })?;
            if !is_valid_import_slug(slug) {
                return Err(SyncError::InvalidConfig(format!(
                    "invalid import safety snapshot source_tag `{slug}`"
                )));
            }
            format!("{IMPORT_SNAPSHOT_PREFIX}{slug}-{created_at_unix_secs}")
        }
    };

    let backups = manager.backups_dir();
    std::fs::create_dir_all(&backups)?;

    // Choose a monotonically higher collision suffix than any existing snapshot of the same
    // `(kind, created_at_unix_secs)` so rapid same-second snapshots never reuse a pruned lower
    // suffix and sort behind older ones.
    let max_same_second_suffix = scan_managed_safety_snapshots(&backups)?
        .into_iter()
        .filter(|(_, parsed, _)| {
            parsed.kind == kind && parsed.created_at_unix_secs == created_at_unix_secs
        })
        .map(|(_, parsed, _)| parsed.collision_suffix)
        .max();

    let (mut id, mut dir, mut suffix) = match max_same_second_suffix {
        None => {
            let candidate = backups.join(&base_prefix);
            if candidate.exists() {
                (
                    format!("{base_prefix}-1"),
                    backups.join(format!("{base_prefix}-1")),
                    2u32,
                )
            } else {
                (base_prefix.clone(), candidate, 1u32)
            }
        }
        Some(max_suffix) => {
            let next = max_suffix.saturating_add(1);
            let next_id = format!("{base_prefix}-{next}");
            (
                next_id.clone(),
                backups.join(&next_id),
                next.saturating_add(1),
            )
        }
    };
    while dir.exists() {
        id = format!("{base_prefix}-{suffix}");
        dir = backups.join(&id);
        suffix = suffix.saturating_add(1);
    }

    std::fs::create_dir_all(&dir)?;

    let write_result = (|| -> Result<(usize, usize), SyncError> {
        let settings_src = manager.settings_path();
        if settings_src.is_file() {
            std::fs::copy(&settings_src, dir.join("settings.toml"))?;
        } else {
            let default_toml = SyncableConfig::default().to_toml_string()?;
            atomic_write_str(&dir.join("settings.toml"), &default_toml)?;
        }
        let profile_count = copy_regular_files(&manager.profiles_dir(), &dir.join("profiles"))?;
        let override_count = copy_regular_files(&manager.overrides_dir(), &dir.join("overrides"))?;
        Ok((profile_count, override_count))
    })();

    let (profile_count, override_count) = match write_result {
        Ok(counts) => counts,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(err);
        }
    };

    // Best-effort retention pruning for this category only; never fail snapshot creation on a
    // stale file lock in an older directory.
    let _ =
        prune_local_safety_snapshots_for_kind(manager, kind, KEEP_LOCAL_SAFETY_SNAPSHOTS_PER_KIND);

    Ok(LocalSafetySnapshot {
        id,
        kind,
        created_at_unix_secs,
        source_tag: source_tag.map(str::to_owned),
        profile_count,
        override_count,
    })
}

/// Lists all managed automatic safety snapshots (`pre-restore-*` and `import-*`) under
/// `manager.backups_dir()`, sorted newest-first.
pub fn list_local_safety_snapshots(
    manager: &ConfigManager,
) -> Result<Vec<LocalSafetySnapshot>, SyncError> {
    let entries = scan_managed_safety_snapshots(&manager.backups_dir())?;
    Ok(entries
        .into_iter()
        .map(|(id, parsed, dir)| LocalSafetySnapshot {
            id,
            kind: parsed.kind,
            created_at_unix_secs: parsed.created_at_unix_secs,
            source_tag: parsed.source_tag,
            profile_count: count_regular_files(&dir.join("profiles")),
            override_count: count_regular_files(&dir.join("overrides")),
        })
        .collect())
}

/// Prunes excess automatic safety snapshots of `kind`, keeping the newest `keep` entries.
///
/// Manual backups (files or non-matching directories) and snapshots of the other kind are never
/// touched. Returns the number of deleted snapshot directories.
pub fn prune_local_safety_snapshots_for_kind(
    manager: &ConfigManager,
    kind: LocalSafetySnapshotKind,
    keep: usize,
) -> Result<usize, SyncError> {
    let entries = scan_managed_safety_snapshots(&manager.backups_dir())?;
    let pending = journal::pending_snapshot(manager)?;
    let mut removed = 0usize;
    let mut seen_for_kind = 0usize;
    for (id, parsed, dir) in entries {
        if parsed.kind != kind || pending.as_deref() == Some(id.as_str()) {
            continue;
        }
        seen_for_kind += 1;
        if seen_for_kind > keep && std::fs::remove_dir_all(&dir).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Prunes excess automatic safety snapshots across both [`LocalSafetySnapshotKind::PreRestore`]
/// and [`LocalSafetySnapshotKind::Import`], keeping the newest `keep_per_kind` entries of each.
///
/// Manual backups are never touched. Returns the total number of deleted snapshot directories.
pub fn prune_local_safety_snapshots(
    manager: &ConfigManager,
    keep_per_kind: usize,
) -> Result<usize, SyncError> {
    let mut removed = 0usize;
    removed += prune_local_safety_snapshots_for_kind(
        manager,
        LocalSafetySnapshotKind::PreRestore,
        keep_per_kind,
    )?;
    removed += prune_local_safety_snapshots_for_kind(
        manager,
        LocalSafetySnapshotKind::Import,
        keep_per_kind,
    )?;
    Ok(removed)
}

/// Validates and atomically restores a managed local safety snapshot by its directory `id`
/// under `manager.backups_dir()`.
///
/// Unlike encrypted archive restores, restoring a safety snapshot never creates another
/// `pre-restore-*` snapshot so undo operations cannot recursively overwrite prior snapshots.
pub fn restore_local_safety_snapshot(
    manager: &ConfigManager,
    id: &str,
) -> Result<SyncableConfig, SyncError> {
    if parse_local_safety_snapshot_id(id).is_none() {
        return Err(SyncError::InvalidConfig(format!(
            "invalid local safety snapshot id `{id}`"
        )));
    }
    restore_snapshot(manager, &manager.backups_dir().join(id), Intent::Start(id))
}

/// Validates and atomically restores a plain safety snapshot directory (`settings.toml`,
/// `profiles/`, `overrides/`) into `manager`, leaving `local.toml`, `state.db`, `runtime/`,
/// and `logs/` untouched.
///
/// Reuses `apply_restore_files_and_commit` so any mid-restore write or commit failure rolls back
/// disk cleanly.
pub fn restore_plain_snapshot_dir(
    manager: &ConfigManager,
    snapshot_dir: &Path,
) -> Result<SyncableConfig, SyncError> {
    restore_snapshot(manager, snapshot_dir, Intent::Plain)
}

fn restore_snapshot(
    manager: &ConfigManager,
    snapshot_dir: &Path,
    intent: Intent<'_>,
) -> Result<SyncableConfig, SyncError> {
    if manager.is_read_only(SchemaDomain::Syncable) {
        return Err(SyncError::InvalidConfig(
            "syncable configuration is in read-only mode (newer schema version on disk); restore refused".into(),
        ));
    }

    let dir_meta = match std::fs::symlink_metadata(snapshot_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(SyncError::NotFound(snapshot_dir.display().to_string()));
        }
        Err(err) => return Err(SyncError::Io(err)),
    };
    if !dir_meta.file_type().is_dir() {
        return Err(SyncError::InvalidArchive(format!(
            "safety snapshot path `{}` is not a regular directory",
            snapshot_dir.display()
        )));
    }

    let settings_path = snapshot_dir.join("settings.toml");
    let settings_meta = match std::fs::symlink_metadata(&settings_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(SyncError::InvalidArchive(
                "local safety snapshot is missing `settings.toml`".into(),
            ));
        }
        Err(err) => return Err(SyncError::Io(err)),
    };
    if !settings_meta.file_type().is_file() {
        return Err(SyncError::InvalidArchive(
            "local safety snapshot `settings.toml` is not a regular file".into(),
        ));
    }

    let mut total_bytes: u64 = settings_meta.len();
    if total_bytes > MAX_UNCOMPRESSED_TOTAL_BYTES {
        return Err(SyncError::InvalidArchive(format!(
            "local safety snapshot exceeds {MAX_UNCOMPRESSED_TOTAL_BYTES} byte limit"
        )));
    }
    let settings_bytes = std::fs::read(&settings_path)?;
    let settings_toml = String::from_utf8(settings_bytes).map_err(|_| {
        SyncError::InvalidArchive("local safety snapshot `settings.toml` is not valid UTF-8".into())
    })?;
    let restored = SyncableConfig::from_toml_str(&settings_toml)?;

    let mut total_entries: usize = 1;
    let profiles = read_snapshot_subdir(
        &snapshot_dir.join("profiles"),
        &mut total_entries,
        &mut total_bytes,
        |name| manager.profile_path(name).map(|_| ()),
    )?;
    let overrides = read_snapshot_subdir(
        &snapshot_dir.join("overrides"),
        &mut total_entries,
        &mut total_bytes,
        |name| manager.override_path(name).map(|_| ()),
    )?;

    intent.commit(manager, &settings_toml, &profiles, &overrides, || {
        apply_restore_files_and_commit(manager, &profiles, &overrides, || {
            manager.save_syncable(&restored)?;
            Ok(())
        })
    })?;

    Ok(restored)
}

fn scan_managed_safety_snapshots(
    backups_dir: &Path,
) -> Result<Vec<(String, ParsedSafetySnapshotId, std::path::PathBuf)>, SyncError> {
    let read_dir = match std::fs::read_dir(backups_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(SyncError::Io(err)),
    };

    let mut found = Vec::new();
    for entry in read_dir {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(parsed) = parse_local_safety_snapshot_id(&name) else {
            continue;
        };
        found.push((name, parsed, entry.path()));
    }

    found.sort_by(|a, b| {
        b.1.created_at_unix_secs
            .cmp(&a.1.created_at_unix_secs)
            .then_with(|| b.1.collision_suffix.cmp(&a.1.collision_suffix))
            .then_with(|| b.0.cmp(&a.0))
    });
    Ok(found)
}

fn copy_regular_files(from: &Path, to: &Path) -> Result<usize, SyncError> {
    let entries = match std::fs::read_dir(from) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(SyncError::Io(err)),
    };
    let mut count = 0usize;
    let mut created = false;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if !created {
            std::fs::create_dir_all(to)?;
            created = true;
        }
        std::fs::copy(entry.path(), to.join(entry.file_name()))?;
        count += 1;
    }
    Ok(count)
}

fn count_regular_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_file()))
        .count()
}

pub(crate) fn read_snapshot_subdir<V>(
    dir: &Path,
    total_entries: &mut usize,
    total_bytes: &mut u64,
    validate_name: V,
) -> Result<BTreeMap<String, Vec<u8>>, SyncError>
where
    V: Fn(&str) -> Result<(), verve_config::ConfigError>,
{
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(SyncError::Io(err)),
    };
    if !meta.file_type().is_dir() {
        return Err(SyncError::InvalidArchive(format!(
            "local safety snapshot subdirectory `{}` is not a regular directory",
            dir.display()
        )));
    }

    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(SyncError::InvalidArchive(format!(
                "local safety snapshot contains unsupported symlink `{}`",
                entry.path().display()
            )));
        }
        if !file_type.is_file() {
            continue;
        }
        *total_entries = total_entries.saturating_add(1);
        if *total_entries > MAX_ARCHIVE_ENTRIES {
            return Err(SyncError::InvalidArchive(format!(
                "local safety snapshot exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
            )));
        }
        let name = entry
            .file_name()
            .to_str()
            .ok_or_else(|| {
                SyncError::InvalidArchive(
                    "local safety snapshot contains a non-UTF-8 file name".into(),
                )
            })?
            .to_owned();
        validate_name(&name)?;
        let len = entry.metadata()?.len();
        *total_bytes = total_bytes.saturating_add(len);
        if *total_bytes > MAX_UNCOMPRESSED_TOTAL_BYTES {
            return Err(SyncError::InvalidArchive(format!(
                "local safety snapshot exceeds {MAX_UNCOMPRESSED_TOTAL_BYTES} byte limit"
            )));
        }
        files.insert(name, std::fs::read(entry.path())?);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use verve_config::{ProfileEntry, ProfileSource};

    fn seed_manager_with_profile(root: &Path, port: u16, profile_id: &str) -> ConfigManager {
        let manager = ConfigManager::open(root).expect("config manager");
        let file_name = format!("{profile_id}.yaml");
        let mut syncable = SyncableConfig {
            mixed_port: port,
            active_profile_id: Some(profile_id.into()),
            ..Default::default()
        };
        syncable.profiles.push(ProfileEntry {
            id: profile_id.into(),
            name: format!("Profile {profile_id}"),
            source: ProfileSource::Local,
            file_name: file_name.clone(),
            merge_file_name: None,
            script_file_name: None,
        });
        manager.save_syncable(&syncable).expect("save syncable");
        manager
            .write_profile_yaml(&file_name, &format!("proxies:\n  - name: {profile_id}\n"))
            .expect("write profile");
        manager
            .write_override_file(
                ConfigManager::GLOBAL_MERGE_FILE,
                &format!("mixed-port: {port}\n"),
            )
            .expect("write override");
        manager
    }

    #[test]
    fn interrupted_snapshot_replay_is_pinned_and_retries_only_the_validated_content() {
        for (kind, tag) in [
            (LocalSafetySnapshotKind::Import, Some("flclash")),
            (LocalSafetySnapshotKind::PreRestore, None),
        ] {
            let tmp = TempDir::new().unwrap();
            let manager = seed_manager_with_profile(tmp.path(), 7891, "orig");
            let snap = create_local_safety_snapshot(&manager, kind, tag).unwrap();
            let dir = manager.backups_dir().join(&snap.id);
            let marker = manager.backups_dir().join(JOURNAL);
            let settings = std::fs::read_to_string(dir.join("settings.toml")).unwrap();
            let profiles = BTreeMap::from([(
                "orig.yaml".into(),
                std::fs::read(dir.join("profiles/orig.yaml")).unwrap(),
            )]);
            let name = ConfigManager::GLOBAL_MERGE_FILE;
            let file = dir.join("overrides").join(name);
            let overrides = BTreeMap::from([(name.to_owned(), std::fs::read(&file).unwrap())]);

            manager
                .write_profile_yaml("extra.yaml", "proxies: []")
                .unwrap();
            manager
                .write_override_file(name, "mixed-port: 9876")
                .unwrap();
            let mut modified = manager.load_syncable().unwrap();
            modified.mixed_port = 9876;
            manager.save_syncable(&modified).unwrap();
            manager
                .write_profile_yaml("orig.yaml", "mode: direct")
                .unwrap();
            // Simulate losing the process between writing files and replacing settings.
            let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Intent::Start(&snap.id).commit(&manager, &settings, &profiles, &overrides, || {
                    apply_restore_files_and_commit(&manager, &profiles, &overrides, || {
                        panic!("interrupted before commit");
                    })
                })
            }));
            assert!(interrupted.is_err());
            drop(manager);
            let manager = ConfigManager::open(tmp.path()).unwrap();
            assert!(marker.is_file());
            assert_eq!(prune_local_safety_snapshots(&manager, 0).unwrap(), 0);
            assert!(restore_local_safety_snapshot(&manager, &snap.id).is_err());

            std::fs::write(&file, "mixed-port: 7892\n").unwrap();
            assert!(recover_interrupted_restore(&manager).is_err());
            assert!(marker.is_file());
            assert_eq!(manager.load_syncable().unwrap().mixed_port, 9876);
            assert_eq!(
                std::fs::read(manager.profile_path("orig.yaml").unwrap()).unwrap(),
                profiles["orig.yaml"]
            );
            std::fs::write(&file, &overrides[name]).unwrap();
            assert!(recover_interrupted_restore(&manager).unwrap());
            assert!(!recover_interrupted_restore(&manager).unwrap());
            assert_eq!(manager.load_syncable().unwrap().mixed_port, 7891);
            assert_eq!(
                manager.read_override_file(name).unwrap(),
                "mixed-port: 7891\n"
            );
            assert_eq!(
                std::fs::read(manager.profile_path("orig.yaml").unwrap()).unwrap(),
                profiles["orig.yaml"]
            );
            assert!(!manager.profile_path("extra.yaml").unwrap().exists());
            assert_eq!(prune_local_safety_snapshots(&manager, 0).unwrap(), 1);
        }
    }

    #[test]
    fn incomplete_rollback_keeps_the_marker_until_the_blocked_file_is_writable() {
        let tmp = TempDir::new().unwrap();
        let manager = seed_manager_with_profile(tmp.path(), 7891, "orig");
        let snap =
            create_local_safety_snapshot(&manager, LocalSafetySnapshotKind::PreRestore, None)
                .unwrap();
        let path = manager.profile_path("orig.yaml").unwrap();
        let name = ConfigManager::GLOBAL_MERGE_FILE;
        let profiles = BTreeMap::from([("orig.yaml".into(), std::fs::read(&path).unwrap())]);
        let overrides = BTreeMap::from([(
            name.to_owned(),
            manager.read_override_file(name).unwrap().into_bytes(),
        )]);
        let settings =
            std::fs::read_to_string(manager.backups_dir().join(&snap.id).join("settings.toml"))
                .unwrap();
        manager
            .write_profile_yaml("orig.yaml", "mode: rule")
            .unwrap();
        let result =
            Intent::Start(&snap.id).commit(&manager, &settings, &profiles, &overrides, || {
                apply_restore_files_and_commit(&manager, &profiles, &overrides, || {
                    std::fs::remove_file(&path)?;
                    std::fs::create_dir(&path)?;
                    Err(SyncError::Backend("injected settings error".into()))
                })
            });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("rollback could not be verified")
        );
        assert!(recover_interrupted_restore(&manager).is_err());
        assert!(manager.backups_dir().join(JOURNAL).exists());
        std::fs::remove_dir(&path).unwrap();
        assert!(recover_interrupted_restore(&manager).unwrap());
        assert_eq!(std::fs::read(path).unwrap(), profiles["orig.yaml"]);
        assert!(!manager.backups_dir().join(JOURNAL).exists());
    }

    #[test]
    fn failed_validation_and_ordinary_write_errors_leave_no_replay() {
        let tmp = TempDir::new().unwrap();
        let manager = seed_manager_with_profile(tmp.path(), 7891, "orig");
        let snap = create_local_safety_snapshot(
            &manager,
            LocalSafetySnapshotKind::Import,
            Some("flclash"),
        )
        .unwrap();
        let dir = manager.backups_dir().join(&snap.id);
        let marker = manager.backups_dir().join(JOURNAL);
        let settings = dir.join("settings.toml");
        let valid = std::fs::read(&settings).unwrap();
        std::fs::write(&settings, "invalid = [").unwrap();
        assert!(restore_local_safety_snapshot(&manager, &snap.id).is_err());
        assert!(!marker.exists());
        std::fs::write(&marker, format!("snapshot:../escape:{}", "0".repeat(64))).unwrap();
        assert!(matches!(
            recover_interrupted_restore(&manager),
            Err(SyncError::InvalidConfig(_))
        ));
        std::fs::remove_file(&marker).unwrap();
        std::fs::write(settings, valid).unwrap();
        // A directory cannot be atomically replaced by an override file.
        let blocked = manager
            .overrides_dir()
            .join(ConfigManager::GLOBAL_MERGE_FILE);
        std::fs::remove_file(&blocked).unwrap();
        std::fs::create_dir(&blocked).unwrap();
        manager
            .write_profile_yaml("orig.yaml", "mode: rule")
            .unwrap();
        assert!(restore_local_safety_snapshot(&manager, &snap.id).is_err());
        assert_eq!(
            manager.read_profile_yaml("orig.yaml").unwrap(),
            "mode: rule"
        );
        assert!(!marker.exists());
        std::fs::remove_dir(blocked).unwrap();
        assert!(!recover_interrupted_restore(&manager).unwrap());
    }

    #[test]
    fn classify_snapshot_ids_strictly_matches_managed_patterns_only() {
        assert_eq!(
            classify_local_safety_snapshot_id("pre-restore-1700000000"),
            Some((LocalSafetySnapshotKind::PreRestore, 1_700_000_000, None))
        );
        assert_eq!(
            classify_local_safety_snapshot_id("pre-restore-1700000000-2"),
            Some((LocalSafetySnapshotKind::PreRestore, 1_700_000_000, None))
        );
        assert_eq!(
            classify_local_safety_snapshot_id("import-clash-verge-rev-1700000123"),
            Some((
                LocalSafetySnapshotKind::Import,
                1_700_000_123,
                Some("clash-verge-rev".into())
            ))
        );
        assert_eq!(
            classify_local_safety_snapshot_id("import-flclash-1700000123-1"),
            Some((
                LocalSafetySnapshotKind::Import,
                1_700_000_123,
                Some("flclash".into())
            ))
        );

        // Manual / non-matching / traversal names must never be classified as managed snapshots.
        assert_eq!(classify_local_safety_snapshot_id("manual-backup"), None);
        assert_eq!(classify_local_safety_snapshot_id("pre-restore-notes"), None);
        assert_eq!(
            classify_local_safety_snapshot_id("pre-restore-1700000000-0"),
            None
        );
        assert_eq!(classify_local_safety_snapshot_id("import-notes"), None);
        assert_eq!(
            classify_local_safety_snapshot_id("import-12345-67890"),
            None
        );
        assert_eq!(
            classify_local_safety_snapshot_id("../pre-restore-1700000000"),
            None
        );
        assert_eq!(
            classify_local_safety_snapshot_id("pre-restore-1700000000/sub"),
            None
        );
    }

    #[test]
    fn retention_keeps_five_per_kind_and_never_deletes_manual_backups() {
        let tmp = TempDir::new().expect("tempdir");
        let manager = seed_manager_with_profile(tmp.path(), 7890, "p1");
        let backups = manager.backups_dir();
        std::fs::create_dir_all(&backups).expect("backups dir");

        // Plant manual backups (both files and directories, including misleading prefixes).
        let manual_file = backups.join("my-manual.verve-backup");
        std::fs::write(&manual_file, b"manual-encrypted").expect("manual file");
        let manual_dir = backups.join("manual-2026");
        std::fs::create_dir_all(&manual_dir).expect("manual dir");
        std::fs::write(manual_dir.join("note.txt"), b"keep me").expect("manual note");
        let misleading_dir = backups.join("pre-restore-my-notes");
        std::fs::create_dir_all(&misleading_dir).expect("misleading dir");

        // Create 7 PreRestore snapshots (timestamps 100..=106).
        for ts in 100..=106 {
            create_local_safety_snapshot_at(
                &manager,
                LocalSafetySnapshotKind::PreRestore,
                None,
                ts,
            )
            .expect("create pre-restore");
        }
        // Create 7 Import snapshots across different clients (timestamps 200..=206).
        let clients = [
            "clash-verge-rev",
            "clash-party",
            "flclash",
            "clash-for-windows",
            "clash-mi",
            "gui-for-clash",
            "sparkle",
        ];
        for (i, client) in clients.iter().enumerate() {
            create_local_safety_snapshot_at(
                &manager,
                LocalSafetySnapshotKind::Import,
                Some(client),
                200 + i as u64,
            )
            .expect("create import");
        }

        let listed = list_local_safety_snapshots(&manager).expect("list");
        let pre_restores: Vec<u64> = listed
            .iter()
            .filter(|s| s.kind == LocalSafetySnapshotKind::PreRestore)
            .map(|s| s.created_at_unix_secs)
            .collect();
        let imports: Vec<u64> = listed
            .iter()
            .filter(|s| s.kind == LocalSafetySnapshotKind::Import)
            .map(|s| s.created_at_unix_secs)
            .collect();

        assert_eq!(pre_restores, vec![106, 105, 104, 103, 102]);
        assert_eq!(imports, vec![206, 205, 204, 203, 202]);

        // Manual files/dirs are completely untouched.
        assert!(manual_file.is_file());
        assert!(manual_dir.join("note.txt").is_file());
        assert!(misleading_dir.is_dir());
    }

    #[test]
    fn restore_local_safety_snapshot_reverts_syncable_domain_without_touching_local_or_creating_extra_snapshots()
     {
        let tmp = TempDir::new().expect("tempdir");
        let manager = seed_manager_with_profile(tmp.path(), 7891, "orig");
        let local_cfg = verve_config::LocalMachineConfig {
            window_width: Some(1234),
            ..Default::default()
        };
        manager.save_local(&local_cfg).expect("save local");

        let snap = create_local_safety_snapshot_at(
            &manager,
            LocalSafetySnapshotKind::PreRestore,
            None,
            1_700_000_500,
        )
        .expect("create snapshot");
        assert_eq!(snap.profile_count, 1);
        assert_eq!(snap.override_count, 1);

        // Mutate syncable domain to a different state.
        let mut modified = manager.load_syncable().expect("load");
        modified.mixed_port = 9999;
        modified.profiles.clear();
        modified.active_profile_id = None;
        manager.save_syncable(&modified).expect("save modified");
        manager
            .write_profile_yaml("extra.yaml", "proxies: []\n")
            .expect("extra profile");

        // Restore the safety snapshot.
        let restored =
            restore_local_safety_snapshot(&manager, &snap.id).expect("restore safety snapshot");
        assert_eq!(restored.mixed_port, 7891);
        assert_eq!(restored.active_profile_id.as_deref(), Some("orig"));
        assert!(manager.profile_path("orig.yaml").unwrap().is_file());
        assert!(!manager.profile_path("extra.yaml").unwrap().exists());
        assert_eq!(
            manager
                .read_override_file(ConfigManager::GLOBAL_MERGE_FILE)
                .unwrap(),
            "mixed-port: 7891\n"
        );
        // Machine-local config untouched.
        assert_eq!(manager.load_local().unwrap().window_width, Some(1234));
        // Restoring a safety snapshot does NOT create a new recursive pre-restore snapshot.
        let listed = list_local_safety_snapshots(&manager).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, snap.id);
    }

    #[test]
    fn restore_local_safety_snapshot_rejects_traversal_and_read_only() {
        let tmp = TempDir::new().expect("tempdir");
        let manager = seed_manager_with_profile(tmp.path(), 7890, "p1");
        let err = restore_local_safety_snapshot(&manager, "../escape")
            .expect_err("traversal must be rejected");
        assert!(matches!(err, SyncError::InvalidConfig(_)));

        let err = restore_local_safety_snapshot(&manager, "pre-restore-9999999")
            .expect_err("missing snapshot must return NotFound");
        assert!(matches!(err, SyncError::NotFound(_)));
    }

    #[test]
    fn restore_encrypted_archive_with_safety_snapshot_skips_snapshot_on_bad_passphrase_and_supports_undo()
     {
        let src_dir = TempDir::new().expect("src tempdir");
        let src = seed_manager_with_profile(src_dir.path(), 8888, "backup-p");
        let (archive, _) = crate::create_encrypted_archive_with_params(
            &src,
            "good-pass",
            crate::ArchiveKdfParams::fast_for_tests(),
        )
        .expect("create encrypted archive");

        let dst_dir = TempDir::new().expect("dst tempdir");
        let dst = seed_manager_with_profile(dst_dir.path(), 7777, "orig-p");

        // Wrong passphrase must fail WITHOUT creating any pre-restore snapshot.
        let err = crate::restore_encrypted_archive_with_safety_snapshot(&dst, &archive, "bad-pass")
            .expect_err("wrong passphrase must fail");
        assert!(matches!(err, SyncError::InvalidPassphraseOrCorrupt(_)));
        assert!(list_local_safety_snapshots(&dst).unwrap().is_empty());

        // Correct passphrase creates a pre-restore snapshot and applies backup.
        let (restored, safety) =
            crate::restore_encrypted_archive_with_safety_snapshot(&dst, &archive, "good-pass")
                .expect("restore with safety snapshot");
        assert_eq!(restored.mixed_port, 8888);
        assert_eq!(safety.kind, LocalSafetySnapshotKind::PreRestore);
        assert!(safety.id.starts_with(PRE_RESTORE_SNAPSHOT_PREFIX));

        // Undo restore brings back original port & profile.
        let undone = restore_local_safety_snapshot(&dst, &safety.id).expect("undo restore");
        assert_eq!(undone.mixed_port, 7777);
        assert_eq!(undone.active_profile_id.as_deref(), Some("orig-p"));
        assert!(dst.profile_path("orig-p.yaml").unwrap().is_file());
        assert!(!dst.profile_path("backup-p.yaml").unwrap().exists());
    }
}
