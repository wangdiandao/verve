//! Startup recovery for `settings.toml` / `local.toml`: rolling `.bak` backups, falling back
//! to the latest readable backup when a file is corrupt, and read-only mode for files written
//! by a newer Verve.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::schema::{MigrationReport, SchemaDomain};
use crate::{ConfigError, atomic_write_bytes, atomic_write_str};

/// Result of a checked configuration save operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Configuration was validated and atomically written to disk.
    Saved,
    /// Save was intentionally skipped because the configuration domain is in read-only mode
    /// (loaded from a newer schema version).
    SkippedReadOnly,
}

/// Why a configuration file was not loaded normally at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoreNoticeKind {
    /// The file could not be parsed or validated. It was moved aside and the configuration
    /// was restored from `backup` (or reset to defaults when no backup was readable).
    Recovered {
        /// Parse / validation error of the original file.
        error: String,
        /// Backup the configuration was restored from (`None` means defaults).
        backup: Option<PathBuf>,
        /// Where the unreadable file was moved (`None` if moving it failed).
        moved_to: Option<PathBuf>,
    },
    /// The file declares a `schema_version` newer than this build supports. It is left
    /// untouched and the domain runs read-only: changes are kept in memory only.
    NewerSchema {
        /// `schema_version` found on disk.
        found: u32,
        /// Highest version this build supports.
        supported: u32,
    },
}

/// Notice describing a recovery or read-only fallback for one configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreNotice {
    /// File name (`settings.toml`, `local.toml`, or `state.db`).
    pub file: String,
    /// What happened.
    #[serde(flatten)]
    pub kind: StoreNoticeKind,
}

/// Per-domain read-only flags shared by clones of a `ConfigManager`.
#[derive(Debug, Default)]
pub(crate) struct ReadOnlyFlags {
    syncable: AtomicBool,
    local: AtomicBool,
}

impl ReadOnlyFlags {
    pub(crate) fn get(&self, domain: SchemaDomain) -> bool {
        match domain {
            SchemaDomain::Syncable => self.syncable.load(Ordering::Relaxed),
            SchemaDomain::Local => self.local.load(Ordering::Relaxed),
            SchemaDomain::StateDb | SchemaDomain::UsageDb => false,
        }
    }

    pub(crate) fn set(&self, domain: SchemaDomain) {
        match domain {
            SchemaDomain::Syncable => self.syncable.store(true, Ordering::Relaxed),
            SchemaDomain::Local => self.local.store(true, Ordering::Relaxed),
            SchemaDomain::StateDb | SchemaDomain::UsageDb => {}
        }
    }
}

/// Rolling backup written before every save (`settings.toml.bak`).
pub fn rolling_backup_path(path: &Path) -> PathBuf {
    with_suffix(path, ".bak")
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

/// Generates a collision-free quarantine path `<path>.broken-<unix-secs>` (appending `-1`, `-2`,
/// ... if multiple corruptions happen within the same second).
pub(crate) fn unique_broken_path(path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let base = with_suffix(path, &format!(".broken-{stamp}"));
    if !base.exists() {
        return base;
    }
    for n in 1..=10_000u32 {
        let candidate = with_suffix(path, &format!(".broken-{stamp}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

/// Copies the current file to its rolling `.bak` when it still parses, so a later corruption
/// can be recovered. A file that already fails to parse (or contains non-UTF-8 corruption) is
/// not copied over a good backup.
pub(crate) fn backup_before_save<T>(
    path: &Path,
    new_content: &str,
    parse: fn(&str) -> Result<(T, MigrationReport), ConfigError>,
) -> Result<(), ConfigError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
            return Ok(());
        }
        Err(err) => return Err(ConfigError::Io(err)),
    };
    if existing == new_content || parse(&existing).is_err() {
        return Ok(());
    }
    atomic_write_bytes(&rolling_backup_path(path), existing.as_bytes())
}

/// Backups to try, newest first: the rolling `.bak`, then pre-migration `.v<N>.bak` files by
/// descending `N`.
fn backup_candidates(path: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![rolling_backup_path(path)];
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return candidates;
    };
    let prefix = format!("{}.v", name.to_string_lossy());
    let mut versioned: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let version = file_name
                .strip_prefix(&prefix)?
                .strip_suffix(".bak")?
                .parse::<u32>()
                .ok()?;
            Some((version, entry.path()))
        })
        .collect();
    versioned.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    candidates.extend(versioned.into_iter().map(|(_, path)| path));
    candidates
}

/// Outcome of [`load_or_recover`].
pub(crate) struct Recovered<T> {
    pub value: T,
    pub notice: Option<StoreNotice>,
    /// The original file must not be overwritten for the rest of this session.
    pub read_only: bool,
}

/// Loads `path`, recovering from corruption or a newer schema instead of failing.
///
/// - Missing file: defaults.
/// - Readable file: the normal (migrating) load; `None` notice.
/// - Newer `schema_version`: decoded as if it were the supported version when possible
///   (unknown keys and individual incompatible enum/field values fall back to defaults while
///   preserving readable settings); the domain becomes read-only.
/// - Unreadable or non-UTF-8 corrupt file: the newest readable backup (or defaults) is used,
///   the broken file is copied to `<file>.broken-<unix-seconds>` (avoiding same-second
///   collisions), and the recovered value is atomically written over `path` without ever
///   leaving `path` absent on disk.
///
/// Only I/O errors other than "not found" and UTF-8 `InvalidData` are returned as errors.
pub(crate) fn load_or_recover<T: Default>(
    domain: SchemaDomain,
    path: &Path,
    parse: fn(&str) -> Result<(T, MigrationReport), ConfigError>,
    serialize: fn(&T) -> Result<String, ConfigError>,
    load_normally: impl FnOnce() -> Result<(T, MigrationReport), ConfigError>,
) -> Result<Recovered<T>, ConfigError> {
    let error = match load_normally() {
        Ok((value, _report)) => {
            return Ok(Recovered {
                value,
                notice: None,
                read_only: false,
            });
        }
        Err(ConfigError::UnsupportedSchemaVersion {
            found,
            max_supported,
            ..
        }) => {
            let raw = std::fs::read_to_string(path)?;
            let value = decode_as_version(&raw, max_supported, parse).unwrap_or_default();
            return Ok(Recovered {
                value,
                notice: Some(StoreNotice {
                    file: domain.as_str().to_owned(),
                    kind: StoreNoticeKind::NewerSchema {
                        found,
                        supported: max_supported,
                    },
                }),
                read_only: true,
            });
        }
        // Recover content corruption (TOML syntax, invalid fields, and non-UTF-8 bytes);
        // other I/O and persistence failures still surface.
        Err(err @ (ConfigError::TomlDeserialize(_) | ConfigError::InvalidField { .. })) => err,
        Err(ConfigError::Io(io_err)) if io_err.kind() == ErrorKind::InvalidData => {
            ConfigError::Io(io_err)
        }
        Err(err) => return Err(err),
    };

    let mut restored = None;
    for candidate in backup_candidates(path) {
        let Ok(raw) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        if let Ok((value, _)) = parse(&raw) {
            restored = Some((value, candidate));
            break;
        }
    }

    let (value, backup) = match restored {
        Some((value, candidate)) => (value, Some(candidate)),
        None => (T::default(), None),
    };
    let recovered_toml = serialize(&value)?;

    // Preserve the broken file via copy before atomically replacing `path` so `path` is never
    // missing on disk if a crash or write failure occurs mid-recovery.
    let broken = unique_broken_path(path);
    let moved_to = std::fs::copy(path, &broken).ok().map(|_| broken);

    if let Err(write_err) = atomic_write_str(path, &recovered_toml) {
        if let Some(ref quarantine_path) = moved_to {
            let _ = std::fs::remove_file(quarantine_path);
        }
        return Err(write_err);
    }

    Ok(Recovered {
        value,
        notice: Some(StoreNotice {
            file: domain.as_str().to_owned(),
            kind: StoreNoticeKind::Recovered {
                error: error.to_string(),
                backup,
                moved_to,
            },
        }),
        read_only: false,
    })
}

/// Decodes a newer-schema document by pretending it is `version`, so fields this build
/// understands are still honored. If a future enum variant or single field fails decoding,
/// prunes only the incompatible keys/entries instead of discarding the entire file.
fn decode_as_version<T>(
    raw: &str,
    version: u32,
    parse: fn(&str) -> Result<(T, MigrationReport), ConfigError>,
) -> Option<T> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut table: toml::Table = toml::from_str(raw).ok()?;
    table.insert(
        "schema_version".into(),
        toml::Value::Integer(i64::from(version)),
    );
    if let Some(value) = try_parse_table(&table, parse) {
        return Some(value);
    }

    // Best-effort partial downgrade: first try dropping only incompatible elements inside
    // `[[profiles]]` (for example a future `ProfileSource` kind), then prune incompatible
    // top-level keys one by one while keeping all valid fields.
    if let Some(toml::Value::Array(profiles)) = table.get("profiles").cloned() {
        let mut kept_profiles = Vec::new();
        for entry in profiles {
            let mut probe = toml::Table::new();
            probe.insert(
                "schema_version".into(),
                toml::Value::Integer(i64::from(version)),
            );
            probe.insert("profiles".into(), toml::Value::Array(vec![entry.clone()]));
            if try_parse_table(&probe, parse).is_some() {
                kept_profiles.push(entry);
            }
        }
        table.insert("profiles".into(), toml::Value::Array(kept_profiles));
        if let Some(value) = try_parse_table(&table, parse) {
            return Some(value);
        }
    }

    let keys: Vec<String> = table
        .keys()
        .filter(|k| k.as_str() != "schema_version")
        .cloned()
        .collect();
    let mut sanitized = toml::Table::new();
    sanitized.insert(
        "schema_version".into(),
        toml::Value::Integer(i64::from(version)),
    );
    for key in keys {
        if let Some(val) = table.get(&key).cloned() {
            sanitized.insert(key.clone(), val);
            if try_parse_table(&sanitized, parse).is_none() {
                sanitized.remove(&key);
            }
        }
    }
    try_parse_table(&sanitized, parse)
}

fn try_parse_table<T>(
    table: &toml::Table,
    parse: fn(&str) -> Result<(T, MigrationReport), ConfigError>,
) -> Option<T> {
    let rewritten = toml::to_string(table).ok()?;
    parse(&rewritten).ok().map(|(value, _)| value)
}
