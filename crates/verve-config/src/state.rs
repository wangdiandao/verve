use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::schema::{
    CURRENT_STATE_DB_SCHEMA_VERSION, MigrationReport, SchemaDomain, backup_path_for_version,
};
use crate::{ConfigError, atomic_write_bytes};

/// Traffic usage and expiration metadata recorded for a subscription profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileUsage {
    /// Profile identifier matching [`crate::ProfileEntry::id`].
    pub profile_id: String,
    /// Uploaded bytes reported by subscription metadata.
    pub upload_bytes: u64,
    /// Downloaded bytes reported by subscription metadata.
    pub download_bytes: u64,
    /// Total quota in bytes, if provided by the subscription.
    pub total_bytes: Option<u64>,
    /// Subscription expiration timestamp in Unix epoch seconds, if provided.
    pub expire_unix_secs: Option<i64>,
    /// Timestamp when this usage record was last refreshed (Unix epoch seconds).
    pub updated_at_unix_secs: i64,
}

/// Audit record stored in `schema_migrations` inside `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDbMigrationRecord {
    /// Target schema version applied by the migration step.
    pub version: u32,
    /// Human-readable description of the migration step.
    pub description: String,
    /// Unix timestamp (seconds) when the migration was committed.
    pub applied_at_unix_secs: i64,
}

/// SQLite WAL-backed store for high-frequency runtime metadata (`state.db`).
#[derive(Debug)]
pub struct StateStore {
    conn: rusqlite::Connection,
}

impl StateStore {
    /// Opens (or creates) `state.db` at `path` with WAL journaling enabled, enforcing
    /// forward-only transactional schema migrations and rejecting future schema versions.
    pub fn open(path: &Path) -> Result<Self, ConfigError> {
        let (store, _report) = Self::open_with_report(path)?;
        Ok(store)
    }

    /// Opens (or creates) `state.db` at `path`, returning both the [`StateStore`] handle
    /// and a [`MigrationReport`] describing any forward schema upgrade and pre-migration backup.
    ///
    /// Guarantees:
    /// - If `PRAGMA user_version` exceeds [`CURRENT_STATE_DB_SCHEMA_VERSION`], returns
    ///   [`ConfigError::UnsupportedSchemaVersion`] immediately before modifying PRAGMAs or tables.
    /// - If an existing on-disk database has `PRAGMA user_version < CURRENT_STATE_DB_SCHEMA_VERSION`,
    ///   creates an atomic standalone backup at `<path>.v<old>.bak` before running transactional
    ///   forward-only migration steps.
    pub fn open_with_report(path: &Path) -> Result<(Self, MigrationReport), ConfigError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let existed_non_empty = path.metadata().map(|meta| meta.len() > 0).unwrap_or(false);

        let mut conn = rusqlite::Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;

        let found_version = read_user_version(&conn)?;
        if found_version > CURRENT_STATE_DB_SCHEMA_VERSION {
            return Err(ConfigError::UnsupportedSchemaVersion {
                domain: SchemaDomain::StateDb,
                found: found_version,
                max_supported: CURRENT_STATE_DB_SCHEMA_VERSION,
            });
        }

        let mut backup_path = None;
        let migrated = if found_version < CURRENT_STATE_DB_SCHEMA_VERSION {
            if existed_non_empty {
                let target_backup = backup_path_for_version(path, found_version);
                write_sqlite_backup(&conn, &target_backup)?;
                backup_path = Some(target_backup);
            }

            configure_pragmas(&conn)?;

            let mut current = found_version;
            while current < CURRENT_STATE_DB_SCHEMA_VERSION {
                apply_migration_step(&mut conn, current)?;
                current += 1;
            }
            existed_non_empty
        } else {
            configure_pragmas(&conn)?;
            false
        };

        let report = if migrated {
            MigrationReport {
                domain: SchemaDomain::StateDb,
                original_version: found_version,
                target_version: CURRENT_STATE_DB_SCHEMA_VERSION,
                migrated: true,
                backup_path,
            }
        } else {
            MigrationReport::up_to_date(SchemaDomain::StateDb, CURRENT_STATE_DB_SCHEMA_VERSION)
        };

        Ok((Self { conn }, report))
    }

    /// Returns the active SQLite `journal_mode` pragma value (lowercased).
    pub fn journal_mode(&self) -> Result<String, ConfigError> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        Ok(mode.to_ascii_lowercase())
    }

    /// Returns the current SQLite `PRAGMA user_version` schema version.
    pub fn schema_version(&self) -> Result<u32, ConfigError> {
        read_user_version(&self.conn)
    }

    /// Lists all recorded forward schema migration steps from `schema_migrations`, ordered by version.
    pub fn applied_migrations(&self) -> Result<Vec<StateDbMigrationRecord>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT version, description, applied_at_unix_secs
             FROM schema_migrations
             ORDER BY version ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let raw_version: i64 = row.get(0)?;
            let version = u32::try_from(raw_version).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Integer,
                    Box::new(err),
                )
            })?;
            Ok(StateDbMigrationRecord {
                version,
                description: row.get(1)?,
                applied_at_unix_secs: row.get(2)?,
            })
        })?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row?);
        }
        Ok(records)
    }

    /// Inserts or updates subscription traffic and expiration metadata for `usage.profile_id`.
    pub fn upsert_profile_usage(&self, usage: &ProfileUsage) -> Result<(), ConfigError> {
        let upload = u64_to_sql_i64("upload_bytes", usage.upload_bytes)?;
        let download = u64_to_sql_i64("download_bytes", usage.download_bytes)?;
        let total = usage
            .total_bytes
            .map(|value| u64_to_sql_i64("total_bytes", value))
            .transpose()?;

        self.conn.execute(
            "INSERT INTO profile_usage (
                profile_id,
                upload_bytes,
                download_bytes,
                total_bytes,
                expire_unix_secs,
                updated_at_unix_secs
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(profile_id) DO UPDATE SET
                upload_bytes = excluded.upload_bytes,
                download_bytes = excluded.download_bytes,
                total_bytes = excluded.total_bytes,
                expire_unix_secs = excluded.expire_unix_secs,
                updated_at_unix_secs = excluded.updated_at_unix_secs",
            params![
                usage.profile_id,
                upload,
                download,
                total,
                usage.expire_unix_secs,
                usage.updated_at_unix_secs
            ],
        )?;
        Ok(())
    }

    /// Updates `updated_at_unix_secs` for `profile_id`, preserving any previously
    /// recorded traffic/expiration fields or inserting a fresh zero-usage row if absent.
    pub fn touch_profile_updated_at(
        &self,
        profile_id: &str,
        updated_at_unix_secs: i64,
    ) -> Result<ProfileUsage, ConfigError> {
        let record = match self.get_profile_usage(profile_id)? {
            Some(mut existing) => {
                existing.updated_at_unix_secs = updated_at_unix_secs;
                existing
            }
            None => ProfileUsage {
                profile_id: profile_id.to_owned(),
                upload_bytes: 0,
                download_bytes: 0,
                total_bytes: None,
                expire_unix_secs: None,
                updated_at_unix_secs,
            },
        };
        self.upsert_profile_usage(&record)?;
        Ok(record)
    }

    /// Fetches traffic and expiration metadata for `profile_id`, if present.
    pub fn get_profile_usage(&self, profile_id: &str) -> Result<Option<ProfileUsage>, ConfigError> {
        let row = self
            .conn
            .query_row(
                "SELECT profile_id, upload_bytes, download_bytes, total_bytes, expire_unix_secs, updated_at_unix_secs
                 FROM profile_usage
                 WHERE profile_id = ?1",
                params![profile_id],
                row_to_profile_usage,
            )
            .optional()?;
        Ok(row)
    }

    /// Lists all persisted profile usage records ordered by `profile_id`.
    pub fn list_profile_usages(&self) -> Result<Vec<ProfileUsage>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT profile_id, upload_bytes, download_bytes, total_bytes, expire_unix_secs, updated_at_unix_secs
             FROM profile_usage
             ORDER BY profile_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_profile_usage)?;
        let mut usages = Vec::new();
        for row in rows {
            usages.push(row?);
        }
        Ok(usages)
    }

    /// Deletes usage and proxy selection metadata associated with `profile_id`.
    pub fn remove_profile_metadata(&self, profile_id: &str) -> Result<(), ConfigError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM profile_usage WHERE profile_id = ?1",
            params![profile_id],
        )?;
        tx.execute(
            "DELETE FROM proxy_selections WHERE profile_id = ?1",
            params![profile_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Persists the user's selected outbound node for `(profile_id, group_name)`.
    pub fn set_proxy_selection(
        &self,
        profile_id: &str,
        group_name: &str,
        node_name: &str,
    ) -> Result<(), ConfigError> {
        self.conn.execute(
            "INSERT INTO proxy_selections (profile_id, group_name, node_name)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(profile_id, group_name) DO UPDATE SET
                node_name = excluded.node_name",
            params![profile_id, group_name, node_name],
        )?;
        Ok(())
    }

    /// Removes the remembered outbound node selection for `(profile_id, group_name)`, if any.
    pub fn remove_proxy_selection(
        &self,
        profile_id: &str,
        group_name: &str,
    ) -> Result<(), ConfigError> {
        self.conn.execute(
            "DELETE FROM proxy_selections
             WHERE profile_id = ?1 AND group_name = ?2",
            params![profile_id, group_name],
        )?;
        Ok(())
    }

    /// Returns all remembered `(group_name -> node_name)` selections for `profile_id`.
    pub fn get_proxy_selections(
        &self,
        profile_id: &str,
    ) -> Result<BTreeMap<String, String>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT group_name, node_name
             FROM proxy_selections
             WHERE profile_id = ?1
             ORDER BY group_name ASC",
        )?;
        let rows = stmt.query_map(params![profile_id], |row| {
            let group: String = row.get(0)?;
            let node: String = row.get(1)?;
            Ok((group, node))
        })?;

        let mut map = BTreeMap::new();
        for row in rows {
            let (group, node) = row?;
            map.insert(group, node);
        }
        Ok(map)
    }

    /// Inserts or updates the latest measured round-trip delay (ms) for `node_name`.
    pub fn set_delay_ms(
        &self,
        node_name: &str,
        delay_ms: u16,
        tested_at_unix_secs: i64,
    ) -> Result<(), ConfigError> {
        self.conn.execute(
            "INSERT INTO delay_cache (node_name, delay_ms, tested_at_unix_secs)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(node_name) DO UPDATE SET
                delay_ms = excluded.delay_ms,
                tested_at_unix_secs = excluded.tested_at_unix_secs",
            params![node_name, i64::from(delay_ms), tested_at_unix_secs],
        )?;
        Ok(())
    }

    /// Returns all cached `(node_name -> delay_ms)` measurements.
    pub fn get_delay_cache(&self) -> Result<BTreeMap<String, u16>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT node_name, delay_ms
             FROM delay_cache
             ORDER BY node_name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let node: String = row.get(0)?;
            let raw_delay: i64 = row.get(1)?;
            let delay = u16::try_from(raw_delay).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Integer,
                    Box::new(err),
                )
            })?;
            Ok((node, delay))
        })?;

        let mut map = BTreeMap::new();
        for row in rows {
            let (node, delay) = row?;
            map.insert(node, delay);
        }
        Ok(map)
    }
}

fn configure_pragmas(conn: &rusqlite::Connection) -> Result<(), ConfigError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;
    Ok(())
}

fn read_user_version(conn: &rusqlite::Connection) -> Result<u32, ConfigError> {
    let raw: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if raw < 0 {
        return Err(ConfigError::InvalidField {
            field: "state_db.user_version",
            value: raw.to_string(),
            reason: "SQLite PRAGMA user_version must be non-negative".into(),
        });
    }
    u32::try_from(raw).map_err(|_| ConfigError::InvalidField {
        field: "state_db.user_version",
        value: raw.to_string(),
        reason: "SQLite PRAGMA user_version exceeds u32 range".into(),
    })
}

fn write_sqlite_backup(conn: &rusqlite::Connection, backup_path: &Path) -> Result<(), ConfigError> {
    let parent = match backup_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;

    let staging_dir = tempfile::Builder::new()
        .prefix(".verve-state-bak-")
        .tempdir_in(parent)?;
    let staged_path = staging_dir.path().join("snapshot.db");
    let staged_str = staged_path.to_str().ok_or_else(|| {
        ConfigError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "SQLite backup staging path is not valid UTF-8",
        ))
    })?;

    conn.execute("VACUUM INTO ?1", params![staged_str])?;
    let bytes = std::fs::read(&staged_path)?;
    atomic_write_bytes(backup_path, &bytes)?;
    Ok(())
}

fn apply_migration_step(
    conn: &mut rusqlite::Connection,
    from_version: u32,
) -> Result<(), ConfigError> {
    match from_version {
        0 => {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS profile_usage (
                    profile_id TEXT PRIMARY KEY,
                    upload_bytes INTEGER NOT NULL,
                    download_bytes INTEGER NOT NULL,
                    total_bytes INTEGER,
                    expire_unix_secs INTEGER,
                    updated_at_unix_secs INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS proxy_selections (
                    profile_id TEXT NOT NULL,
                    group_name TEXT NOT NULL,
                    node_name TEXT NOT NULL,
                    PRIMARY KEY (profile_id, group_name)
                );

                CREATE TABLE IF NOT EXISTS delay_cache (
                    node_name TEXT PRIMARY KEY,
                    delay_ms INTEGER NOT NULL,
                    tested_at_unix_secs INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    description TEXT NOT NULL,
                    applied_at_unix_secs INTEGER NOT NULL
                );",
            )?;

            let now_secs = current_unix_secs();
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, description, applied_at_unix_secs)
                 VALUES (?1, ?2, ?3)",
                params![1i64, "v1 baseline runtime metadata schema", now_secs],
            )?;
            tx.execute_batch("PRAGMA user_version = 1;")?;
            tx.commit()?;
            Ok(())
        }
        other => Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::StateDb,
            found: other,
            max_supported: CURRENT_STATE_DB_SCHEMA_VERSION,
        }),
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| i64::try_from(dur.as_secs()).ok())
        .unwrap_or(0)
}

fn row_to_profile_usage(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileUsage> {
    let profile_id: String = row.get(0)?;
    let upload_raw: i64 = row.get(1)?;
    let download_raw: i64 = row.get(2)?;
    let total_raw: Option<i64> = row.get(3)?;
    let expire_unix_secs: Option<i64> = row.get(4)?;
    let updated_at_unix_secs: i64 = row.get(5)?;

    let upload_bytes = sql_i64_to_u64(1, upload_raw)?;
    let download_bytes = sql_i64_to_u64(2, download_raw)?;
    let total_bytes = total_raw
        .map(|value| sql_i64_to_u64(3, value))
        .transpose()?;

    Ok(ProfileUsage {
        profile_id,
        upload_bytes,
        download_bytes,
        total_bytes,
        expire_unix_secs,
        updated_at_unix_secs,
    })
}

fn u64_to_sql_i64(field: &'static str, value: u64) -> Result<i64, ConfigError> {
    i64::try_from(value).map_err(|_| ConfigError::InvalidField {
        field,
        value: value.to_string(),
        reason: "value exceeds SQLite signed 64-bit integer range".into(),
    })
}

fn sql_i64_to_u64(column: usize, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Integer,
            Box::new(err),
        )
    })
}
