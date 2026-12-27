use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::ConfigError;

/// Current frozen stable schema version for `settings.toml` (`SyncableConfig`).
pub const CURRENT_SYNCABLE_SCHEMA_VERSION: u32 = 1;

/// Current frozen stable schema version for `local.toml` (`LocalMachineConfig`).
pub const CURRENT_LOCAL_SCHEMA_VERSION: u32 = 1;

/// Current frozen stable schema version for `state.db` (`StateStore`, stored in SQLite `PRAGMA user_version`).
pub const CURRENT_STATE_DB_SCHEMA_VERSION: u32 = 1;

/// Backward-compatible alias for the current TOML configuration schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = CURRENT_SYNCABLE_SCHEMA_VERSION;

/// Configuration persistence domain tracked by deterministic forward migrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SchemaDomain {
    /// Syncable user settings persisted to `settings.toml`.
    Syncable,
    /// Machine-local settings persisted to `local.toml`.
    Local,
    /// SQLite WAL runtime metadata database persisted to `state.db`.
    StateDb,
    /// Opt-in local aggregate history stored separately in `usage.db`.
    UsageDb,
}

impl SchemaDomain {
    /// Returns the canonical on-disk artifact label for this domain.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Syncable => "settings.toml",
            Self::Local => "local.toml",
            Self::StateDb => "state.db",
            Self::UsageDb => "usage.db",
        }
    }
}

impl fmt::Display for SchemaDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary describing whether loading a domain performed a forward schema migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Persistence domain that was opened or loaded.
    pub domain: SchemaDomain,
    /// Schema version found on disk prior to migration (or `target_version` for brand-new stores).
    pub original_version: u32,
    /// Target schema version active after loading or migration.
    pub target_version: u32,
    /// `true` when an older on-disk schema was upgraded forward.
    pub migrated: bool,
    /// Path to the atomic pre-migration backup (`<file>.v<old>.bak`), if written to disk.
    pub backup_path: Option<PathBuf>,
}

impl MigrationReport {
    /// Constructs a report for a freshly initialized or already up-to-date store.
    pub(crate) fn up_to_date(domain: SchemaDomain, version: u32) -> Self {
        Self {
            domain,
            original_version: version,
            target_version: version,
            migrated: false,
            backup_path: None,
        }
    }
}

/// Computes the deterministic pre-migration backup path (`<file>.v<old_version>.bak`)
/// in the same directory as `path`.
pub fn backup_path_for_version(path: &Path, old_version: u32) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(format!(".v{old_version}.bak"));
    PathBuf::from(os)
}

/// Parses a TOML document, enforces the future-version guard, runs deterministic
/// step-by-step forward migrations (`version -> version + 1`), and deserializes into `T`.
pub(crate) fn parse_and_migrate_toml<T, F>(
    domain: SchemaDomain,
    raw: &str,
    max_supported: u32,
    mut migrate_step: F,
) -> Result<(T, MigrationReport), ConfigError>
where
    T: DeserializeOwned,
    F: FnMut(u32, &mut toml::Table) -> Result<(), ConfigError>,
{
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut table: toml::Table = toml::from_str(raw)?;
    let original_version = extract_schema_version(&table)?;

    if original_version > max_supported {
        return Err(ConfigError::UnsupportedSchemaVersion {
            domain,
            found: original_version,
            max_supported,
        });
    }

    let mut current = original_version;
    while current < max_supported {
        migrate_step(current, &mut table)?;
        current += 1;
        table.insert(
            "schema_version".into(),
            toml::Value::Integer(i64::from(current)),
        );
    }

    let decoded = toml::Value::Table(table).try_into::<T>()?;
    let report = MigrationReport {
        domain,
        original_version,
        target_version: max_supported,
        migrated: original_version < max_supported,
        backup_path: None,
    };
    Ok((decoded, report))
}

fn extract_schema_version(table: &toml::Table) -> Result<u32, ConfigError> {
    match table.get("schema_version") {
        None => Ok(0),
        Some(toml::Value::Integer(raw)) => {
            if *raw < 0 {
                return Err(ConfigError::InvalidField {
                    field: "schema_version",
                    value: raw.to_string(),
                    reason: "schema_version must be non-negative".into(),
                });
            }
            u32::try_from(*raw).map_err(|_| ConfigError::InvalidField {
                field: "schema_version",
                value: raw.to_string(),
                reason: "schema_version exceeds u32 range".into(),
            })
        }
        Some(other) => Err(ConfigError::InvalidField {
            field: "schema_version",
            value: other.to_string(),
            reason: "schema_version must be an integer".into(),
        }),
    }
}

/// Validates that `name` is a single, non-empty relative file name safe on all platforms
/// (Windows, macOS, and Linux).
pub(crate) fn validate_safe_file_name(field: &'static str, name: &str) -> Result<(), ConfigError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name must be non-empty without leading or trailing whitespace".into(),
        });
    }
    if name.len() > 255 {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name must not exceed 255 bytes".into(),
        });
    }
    if name.ends_with('.') {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name must not end with a dot".into(),
        });
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name must not contain path separators or traversal segments".into(),
        });
    }
    if name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name contains illegal or control characters".into(),
        });
    }
    if is_windows_reserved_name(name) {
        return Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name uses a reserved Windows device name".into(),
        });
    }
    let mut components = std::path::Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(()),
        _ => Err(ConfigError::InvalidField {
            field,
            value: name.to_owned(),
            reason: "file name must be a single normal path component".into(),
        }),
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct DummyDoc {
        schema_version: u32,
        trace: Vec<String>,
    }

    #[test]
    fn parse_and_migrate_runs_steps_sequentially_from_v0_to_target() {
        let raw = "trace = [\"init\"]\n";
        let mut steps_seen = Vec::new();
        let (doc, report): (DummyDoc, MigrationReport) =
            parse_and_migrate_toml(SchemaDomain::Syncable, raw, 3, |from, table| {
                steps_seen.push(from);
                if let Some(toml::Value::Array(arr)) = table.get_mut("trace") {
                    arr.push(toml::Value::String(format!("v{from}->v{}", from + 1)));
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(steps_seen, vec![0, 1, 2]);
        assert_eq!(doc.schema_version, 3);
        assert_eq!(doc.trace, vec!["init", "v0->v1", "v1->v2", "v2->v3"]);
        assert!(report.migrated);
        assert_eq!(report.original_version, 0);
        assert_eq!(report.target_version, 3);
    }
}
