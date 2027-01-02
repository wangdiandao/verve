pub(crate) mod history;

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::atomic::{persist_temp_with_retry, rename_with_retry};
use crate::recovery::{StoreNotice, StoreNoticeKind};
use crate::schema::{
    CURRENT_STATE_DB_SCHEMA_VERSION, MigrationReport, SchemaDomain, backup_path_for_version,
};

/// Maximum allowed UTF-8 byte length for a single `kv_meta` value (4 KiB).
pub const MAX_KV_META_VALUE_BYTES: usize = 4096;

/// `kv_meta` key prefix for per-profile subscription HTTP cache metadata (`sub_http:<profile_id>`).
pub const KV_META_SUB_HTTP_PREFIX: &str = "sub_http:";

/// Per-profile, machine-local grants for inbound definitions from remote subscriptions.
pub const KV_META_INBOUND_PREFIX: &str = "sub_inbound:";

/// `kv_meta` key storing the advisory privileged-service installation receipt (`service:receipt`).
///
/// Used solely by `verve-core` for UI/diagnostic drift classification (`ServiceDriftReason`);
/// `verve-service` never reads or trusts this entry.
pub const KV_META_SERVICE_RECEIPT_KEY: &str = "service:receipt";

/// `kv_meta` key storing serialized WebDAV scheduled sync timestamps, backoff, and last status.
pub const KV_META_WEBDAV_LAST_SYNC: &str = "webdav:last_sync";

/// `kv_meta` key storing the local SHA-256 fingerprint of the last uploaded syncable domain.
pub const KV_META_WEBDAV_FINGERPRINT: &str = "webdav:fingerprint";

/// `kv_meta` key storing the last GeoData update check Unix timestamp (seconds).
pub const KV_META_GEO_LAST_CHECKED: &str = "geo:last_checked";

/// `kv_meta` key storing the serialized summary of the most recent GeoData update result.
pub const KV_META_GEO_LAST_RESULT: &str = "geo:last_result";

const ADDITIVE_TABLES_DDL: &str = "CREATE TABLE IF NOT EXISTS kv_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at_unix_secs INTEGER NOT NULL
);";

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
    /// Returns `true` when `err` indicates on-disk SQLite corruption (`SQLITE_CORRUPT` or
    /// `SQLITE_NOTADB`).
    pub fn is_corruption_error(err: &ConfigError) -> bool {
        match err {
            ConfigError::Sqlite(rusqlite::Error::SqliteFailure(ffi_err, _)) => matches!(
                ffi_err.code,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
            ),
            _ => false,
        }
    }

    /// Opens (or creates) `state.db` at `path` with WAL journaling enabled, enforcing
    /// forward-only transactional schema migrations and rejecting future schema versions.
    pub fn open(path: &Path) -> Result<Self, ConfigError> {
        let (store, _report) = Self::open_with_report(path)?;
        Ok(store)
    }

    /// Opens (or creates) `state.db` at `path`, automatically recovering from on-disk SQLite
    /// corruption (`SQLITE_CORRUPT`, `SQLITE_NOTADB`, or corruption reported by `PRAGMA quick_check(1)`).
    ///
    /// When corruption is detected, `state.db` and its `-wal` / `-shm` sidecars are quarantined
    /// to `<path>.broken-<ts>` (and sibling `-wal`/`-shm` suffixes), a fresh database is created,
    /// and a [`StoreNotice`] with [`StoreNoticeKind::Recovered`] is returned. Non-corruption
    /// errors (such as [`ConfigError::UnsupportedSchemaVersion`] or I/O permission errors) are
    /// propagated untouched.
    pub fn open_or_recover(path: &Path) -> Result<(Self, Option<StoreNotice>), ConfigError> {
        let corruption_reason = match Self::open_with_report(path) {
            Ok((store, _report)) => match classify_quick_check(store.conn.query_row(
                "PRAGMA quick_check(1)",
                [],
                |row| row.get(0),
            ))? {
                None => return Ok((store, None)),
                Some(reason) => {
                    drop(store);
                    reason
                }
            },
            Err(err) if Self::is_corruption_error(&err) => err.to_string(),
            Err(err) => return Err(err),
        };

        let moved_to = Some(crate::quarantine::move_database(path, rename_with_retry)?);
        let fresh = Self::open(path)?;
        Ok((
            fresh,
            Some(StoreNotice {
                file: SchemaDomain::StateDb.as_str().to_owned(),
                kind: StoreNoticeKind::Recovered {
                    error: corruption_reason,
                    backup: None,
                    moved_to,
                },
            }),
        ))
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
                current = apply_migration_step(&mut conn, current)?;
            }
            existed_non_empty
        } else {
            configure_pragmas(&conn)?;
            false
        };

        ensure_additive_tables(&mut conn)?;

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
    ///
    /// Values exceeding SQLite's signed 64-bit integer range (`i64::MAX`) are handled cleanly
    /// instead of failing: `upload_bytes` and `download_bytes` saturate at `i64::MAX`, and
    /// `total_bytes > i64::MAX` is stored as `NULL` (`None`, representing unlimited quota).
    pub fn upsert_profile_usage(&self, usage: &ProfileUsage) -> Result<(), ConfigError> {
        let upload = saturate_u64_to_sql_i64(usage.upload_bytes);
        let download = saturate_u64_to_sql_i64(usage.download_bytes);
        let total = usage
            .total_bytes
            .and_then(|value| i64::try_from(value).ok());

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

    /// Atomically updates `updated_at_unix_secs` for `profile_id` in a single SQL upsert,
    /// preserving any previously recorded traffic/expiration fields or inserting a fresh
    /// zero-usage row if absent.
    pub fn touch_profile_updated_at(
        &self,
        profile_id: &str,
        updated_at_unix_secs: i64,
    ) -> Result<ProfileUsage, ConfigError> {
        let record = self.conn.query_row(
            "INSERT INTO profile_usage (
                profile_id,
                upload_bytes,
                download_bytes,
                total_bytes,
                expire_unix_secs,
                updated_at_unix_secs
             ) VALUES (?1, 0, 0, NULL, NULL, ?2)
             ON CONFLICT(profile_id) DO UPDATE SET
                updated_at_unix_secs = excluded.updated_at_unix_secs
             RETURNING profile_id, upload_bytes, download_bytes, total_bytes, expire_unix_secs, updated_at_unix_secs",
            params![profile_id, updated_at_unix_secs],
            row_to_profile_usage,
        )?;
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

    /// Deletes usage, proxy selection, subscription HTTP metadata and inbound grants
    /// associated with `profile_id` inside an `IMMEDIATE` transaction so WAL write-lock contention
    /// honors `busy_timeout`.
    pub fn remove_profile_metadata(&self, profile_id: &str) -> Result<(), ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM profile_usage WHERE profile_id = ?1",
            params![profile_id],
        )?;
        tx.execute(
            "DELETE FROM proxy_selections WHERE profile_id = ?1",
            params![profile_id],
        )?;
        history::purge(&tx, profile_id)?;
        let sub_http_key = format!("{KV_META_SUB_HTTP_PREFIX}{profile_id}");
        let inbound_key = format!("{KV_META_INBOUND_PREFIX}{profile_id}");
        tx.execute(
            "DELETE FROM kv_meta WHERE key IN (?1, ?2)",
            params![sub_http_key, inbound_key],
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

    /// Returns all cached `(node_name -> (delay_ms, tested_at_unix_secs))` measurements.
    pub fn get_delay_cache_entries(&self) -> Result<BTreeMap<String, (u16, i64)>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT node_name, delay_ms, tested_at_unix_secs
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
            let tested_at_unix_secs: i64 = row.get(2)?;
            Ok((node, (delay, tested_at_unix_secs)))
        })?;

        let mut map = BTreeMap::new();
        for row in rows {
            let (node, entry) = row?;
            map.insert(node, entry);
        }
        Ok(map)
    }

    /// Fetches a namespaced metadata value and its `updated_at_unix_secs` timestamp from `kv_meta`.
    pub fn get_kv_meta(&self, key: &str) -> Result<Option<(String, i64)>, ConfigError> {
        let row = self
            .conn
            .query_row(
                "SELECT value, updated_at_unix_secs
                 FROM kv_meta
                 WHERE key = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Inserts or updates a namespaced metadata entry in `kv_meta`.
    ///
    /// Rejects blank keys and values exceeding [`MAX_KV_META_VALUE_BYTES`] (4 KiB).
    pub fn set_kv_meta(
        &self,
        key: &str,
        value: &str,
        updated_at_unix_secs: i64,
    ) -> Result<(), ConfigError> {
        if key.trim().is_empty() {
            return Err(ConfigError::InvalidField {
                field: "kv_meta.key",
                value: key.to_owned(),
                reason: "kv_meta key must not be empty or whitespace".into(),
            });
        }
        if value.len() > MAX_KV_META_VALUE_BYTES {
            return Err(ConfigError::InvalidField {
                field: "kv_meta.value",
                value: format!("{} bytes", value.len()),
                reason: format!("kv_meta value must not exceed {MAX_KV_META_VALUE_BYTES} bytes"),
            });
        }

        self.conn.execute(
            "INSERT INTO kv_meta (key, value, updated_at_unix_secs)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at_unix_secs = excluded.updated_at_unix_secs",
            params![key, value, updated_at_unix_secs],
        )?;
        Ok(())
    }

    /// Deletes a single namespaced metadata entry from `kv_meta`, if present.
    pub fn delete_kv_meta(&self, key: &str) -> Result<(), ConfigError> {
        self.conn
            .execute("DELETE FROM kv_meta WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Deletes all `kv_meta` entries whose key starts with `prefix` (exact, case-sensitive match),
    /// returning the number of deleted rows.
    ///
    /// Rejects an empty `prefix` to prevent accidental full-table clears.
    pub fn delete_kv_meta_prefix(&self, prefix: &str) -> Result<usize, ConfigError> {
        if prefix.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "kv_meta.prefix",
                value: String::new(),
                reason: "kv_meta prefix must not be empty".into(),
            });
        }

        let deleted = self.conn.execute(
            "DELETE FROM kv_meta WHERE substr(key, 1, length(?1)) = ?1",
            params![prefix],
        )?;
        Ok(deleted)
    }
}

fn classify_quick_check(result: rusqlite::Result<String>) -> Result<Option<String>, ConfigError> {
    match result.map_err(ConfigError::from) {
        Ok(result) if result.eq_ignore_ascii_case("ok") => Ok(None),
        Ok(other) => Ok(Some(format!("SQLite quick_check failed: {other}"))),
        Err(err) if StateStore::is_corruption_error(&err) => Ok(Some(err.to_string())),
        Err(err) => Err(err),
    }
}

#[test]
fn quick_check_only_rebuilds_for_corruption() {
    use rusqlite::ffi;
    let check = |code| {
        classify_quick_check(Err(rusqlite::Error::SqliteFailure(
            ffi::Error::new(code),
            None,
        )))
    };
    for code in [
        ffi::SQLITE_BUSY,
        ffi::SQLITE_IOERR,
        ffi::SQLITE_LOCKED,
        ffi::SQLITE_READONLY,
    ] {
        assert!(matches!(check(code), Err(ConfigError::Sqlite(_))));
    }
    for code in [ffi::SQLITE_CORRUPT, ffi::SQLITE_NOTADB] {
        assert!(check(code).unwrap().is_some());
    }
    assert!(
        classify_quick_check(Ok("bad page".into()))
            .unwrap()
            .is_some()
    );
    assert_eq!(classify_quick_check(Ok("ok".into())).unwrap(), None);
}

fn ensure_additive_tables(conn: &mut rusqlite::Connection) -> Result<(), ConfigError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(ADDITIVE_TABLES_DDL)?;
    tx.execute_batch(history::DDL)?;
    tx.commit()?;
    Ok(())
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

    if let Some(staged_str) = staged_path.to_str() {
        // Fast zero-RAM-copy path: VACUUM INTO directly on the same filesystem, fsync, then rename.
        conn.execute("VACUUM INTO ?1", params![staged_str])?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&staged_path)?
            .sync_all()?;
        rename_with_retry(&staged_path, backup_path).map_err(|err| ConfigError::Persist {
            path: backup_path.to_path_buf(),
            source: err,
        })?;
        return Ok(());
    }

    // Fallback for non-UTF-8 destination directories on Unix: VACUUM INTO a UTF-8 system temp
    // directory, then stream-copy (without loading the full DB into RAM) into a same-dir temp file.
    let fallback_dir = tempfile::Builder::new()
        .prefix(".verve-state-bak-")
        .tempdir()?;
    let fallback_path = fallback_dir.path().join("snapshot.db");
    let fallback_str = fallback_path.to_str().ok_or_else(|| {
        ConfigError::Io(std::io::Error::new(
            ErrorKind::InvalidInput,
            "SQLite fallback temp path is not valid UTF-8",
        ))
    })?;
    conn.execute("VACUUM INTO ?1", params![fallback_str])?;

    let mut src = std::fs::File::open(&fallback_path)?;
    let mut dst = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(&mut src, &mut dst)?;
    dst.as_file().sync_all()?;
    persist_temp_with_retry(dst, backup_path)
}

fn apply_migration_step(
    conn: &mut rusqlite::Connection,
    from_version: u32,
) -> Result<u32, ConfigError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Re-check `PRAGMA user_version` inside the IMMEDIATE write lock so concurrent openers
    // never race or apply the same migration step twice.
    let current_version = read_user_version(&tx)?;
    if current_version > CURRENT_STATE_DB_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::StateDb,
            found: current_version,
            max_supported: CURRENT_STATE_DB_SCHEMA_VERSION,
        });
    }
    if current_version > from_version {
        return Ok(current_version);
    }

    match current_version {
        0 => {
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
            tx.execute_batch(ADDITIVE_TABLES_DDL)?;
            tx.execute_batch(history::DDL)?;

            let now_secs = current_unix_secs();
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations (version, description, applied_at_unix_secs)
                 VALUES (?1, ?2, ?3)",
                params![1i64, "v1 baseline runtime metadata schema", now_secs],
            )?;
            tx.execute_batch("PRAGMA user_version = 1;")?;
            tx.commit()?;
            Ok(1)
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

fn saturate_u64_to_sql_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(crate) fn sql_i64_to_u64(column: usize, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Integer,
            Box::new(err),
        )
    })
}
