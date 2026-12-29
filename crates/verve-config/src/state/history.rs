//! Device-local, source-bound subscription revisions and the file replacement journal.

use super::{KV_META_SUB_HTTP_PREFIX, StateStore};
use crate::ConfigError;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

const MAX_VERSIONS: i64 = 5;
const MAX_BYTES: i64 = 100 * 1024 * 1024;

pub(super) const DDL: &str = "
CREATE TABLE IF NOT EXISTS subscription_heads (
    profile_id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    paused INTEGER NOT NULL DEFAULT 0,
    changed_source INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS subscription_revisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id TEXT NOT NULL REFERENCES subscription_heads(profile_id) ON DELETE CASCADE,
    archived_at INTEGER NOT NULL,
    yaml BLOB NOT NULL,
    pending_digest TEXT
);
CREATE INDEX IF NOT EXISTS subscription_history_by_profile
    ON subscription_revisions(profile_id, id);
CREATE UNIQUE INDEX IF NOT EXISTS subscription_pending_write
    ON subscription_revisions(profile_id) WHERE pending_digest IS NOT NULL;
";

/// A saved subscription source. The raw YAML stays in the local store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionRevision {
    /// Stable, never reused identifier within this store.
    pub id: i64,
    /// Time the version entered history, in seconds since the Unix epoch.
    pub archived_at: i64,
    /// Size of the source file in bytes.
    pub bytes: u64,
}

/// Snapshot returned to the profile history sheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionHistory {
    /// Whether scheduled updates are paused for this source.
    pub paused: bool,
    /// Newest first.
    pub revisions: Vec<SubscriptionRevision>,
}

pub(super) fn purge(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM subscription_heads WHERE profile_id=?1", [id])?;
    Ok(())
}

fn invalidate(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM kv_meta WHERE key=?1",
        [format!("{KV_META_SUB_HTTP_PREFIX}{id}")],
    )?;
    Ok(())
}

fn missing() -> ConfigError {
    ConfigError::InvalidField {
        field: "subscription_history",
        value: String::new(),
        reason: "revision no longer available".into(),
    }
}

fn prune(tx: &Transaction<'_>, id: &str, limit: i64) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM subscription_revisions WHERE id IN (
        SELECT id FROM subscription_revisions
        WHERE profile_id=?1 AND pending_digest IS NULL
        ORDER BY id DESC LIMIT -1 OFFSET ?2
    )",
        params![id, MAX_VERSIONS],
    )?;
    // SQLite can read length(BLOB) from the record header without loading the source.
    tx.execute(
        "DELETE FROM subscription_revisions WHERE id IN (
        SELECT id FROM (
            SELECT id, sum(length(yaml)) OVER (ORDER BY id DESC) AS retained_bytes
            FROM subscription_revisions WHERE pending_digest IS NULL
        ) WHERE retained_bytes > ?1
    )",
        [limit],
    )?;
    Ok(())
}

impl StateStore {
    /// Bind a profile to its new URL digest. The existing file belongs to the old source
    /// until the first successful download, so it may only serve as a rollback copy.
    pub fn change_subscription_source(&self, id: &str, source: &str) -> Result<(), ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        purge(&tx, id)?;
        invalidate(&tx, id)?;
        tx.execute(
            "INSERT INTO subscription_heads(profile_id,source,changed_source) VALUES(?1,?2,1)",
            params![id, source],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove metadata and previous sources when a profile no longer exists.
    pub fn clear_subscription_history(&self, id: &str) -> Result<(), ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        purge(&tx, id)?;
        invalidate(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    /// Known local sources for reconciliation after startup and backup restoration.
    pub fn subscription_sources(&self) -> Result<Vec<(String, String)>, ConfigError> {
        let mut q = self
            .conn
            .prepare("SELECT profile_id,source FROM subscription_heads")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Pause this URL without changing revisions or HTTP validators.
    pub fn pause_subscription(&self, id: &str, source: &str) -> Result<(), ConfigError> {
        if self.conn.execute(
            "INSERT INTO subscription_heads(profile_id,source,paused) VALUES(?1,?2,1)
             ON CONFLICT(profile_id) DO UPDATE SET paused=1 WHERE source=excluded.source",
            params![id, source],
        )? == 0
        {
            return Err(missing());
        }
        Ok(())
    }

    /// True until a successful manual update resumes scheduling.
    pub fn subscription_paused(&self, id: &str) -> Result<bool, ConfigError> {
        Ok(self
            .conn
            .query_row(
                "SELECT paused FROM subscription_heads WHERE profile_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Return only committed revisions from the current URL.
    pub fn subscription_history(
        &self,
        id: &str,
        source: &str,
    ) -> Result<SubscriptionHistory, ConfigError> {
        let mut q = self.conn.prepare(
            "SELECT id,archived_at,length(yaml) FROM subscription_revisions
            JOIN subscription_heads USING(profile_id)
            WHERE profile_id=?1 AND source=?2 AND pending_digest IS NULL ORDER BY id DESC",
        )?;
        let revisions = q
            .query_map(params![id, source], |r| {
                Ok(SubscriptionRevision {
                    id: r.get(0)?,
                    archived_at: r.get(1)?,
                    bytes: u64::from(r.get::<_, u32>(2)?),
                })
            })?
            .collect::<Result<_, _>>()?;
        let paused = self
            .conn
            .query_row(
                "SELECT paused FROM subscription_heads WHERE profile_id=?1 AND source=?2",
                params![id, source],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        Ok(SubscriptionHistory { paused, revisions })
    }

    /// Load a revision after checking both profile identity and source ownership.
    pub fn subscription_revision(
        &self,
        id: &str,
        source: &str,
        revision: i64,
    ) -> Result<String, ConfigError> {
        let raw: Vec<u8> = self
            .conn
            .query_row(
                "SELECT yaml FROM subscription_revisions
            JOIN subscription_heads USING(profile_id)
            WHERE profile_id=?1 AND source=?2 AND id=?3 AND pending_digest IS NULL",
                params![id, source, revision],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(missing)?;
        String::from_utf8(raw).map_err(|_| missing())
    }

    /// Journal the original file before replacing it. A second write to the same profile
    /// must wait for the current replacement to finish or be recovered.
    pub fn begin_subscription_write(
        &self,
        id: &str,
        source: &str,
        previous: &str,
        candidate_digest: &str,
        now: i64,
    ) -> Result<i64, ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO subscription_heads(profile_id,source) VALUES(?1,?2)",
            params![id, source],
        )?;
        let changed = tx.execute(
            "INSERT INTO subscription_revisions(profile_id,archived_at,yaml,pending_digest)
            SELECT profile_id,?3,?4,?5 FROM subscription_heads WHERE profile_id=?1 AND source=?2",
            params![id, source, now, previous.as_bytes(), candidate_digest],
        )?;
        if changed == 0 {
            return Err(missing());
        }
        let token = tx.last_insert_rowid();
        tx.commit()?;
        Ok(token)
    }

    /// Publish a completed write, clear stale validators and update automatic scheduling.
    /// An unchanged refresh has no write token and keeps its validators.
    pub fn finish_subscription_write(
        &self,
        id: &str,
        token: Option<i64>,
        restored: bool,
    ) -> Result<(), ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(token) = token {
            let changed = tx.execute(
                "UPDATE subscription_revisions SET pending_digest=NULL
                WHERE id=?1 AND profile_id=?2 AND pending_digest IS NOT NULL",
                params![token, id],
            )?;
            if changed == 0 {
                return Err(missing());
            }
            tx.execute(
                "DELETE FROM subscription_revisions WHERE id=?1 AND profile_id IN (
                SELECT profile_id FROM subscription_heads WHERE changed_source=1
            )",
                [token],
            )?;
            prune(&tx, id, MAX_BYTES)?;
        }
        if token.is_some() || restored {
            invalidate(&tx, id)?;
        }
        tx.execute(
            "UPDATE subscription_heads SET paused=?2,changed_source=0 WHERE profile_id=?1",
            params![id, restored],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Load the candidate digest and previous source for interrupted write recovery.
    pub fn pending_subscription_write(
        &self,
        id: &str,
    ) -> Result<Option<(String, String)>, ConfigError> {
        let pending: Option<(String, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT pending_digest,yaml FROM subscription_revisions
            WHERE profile_id=?1 AND pending_digest IS NOT NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        pending
            .map(|(digest, raw)| Ok((digest, String::from_utf8(raw).map_err(|_| missing())?)))
            .transpose()
    }

    /// Forget a failed write after the old file is safe. Invalidate HTTP validators on
    /// startup recovery, where the file could also have changed outside Verve.
    pub fn abort_subscription_write(&self, id: &str, recovered: bool) -> Result<(), ConfigError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM subscription_revisions WHERE profile_id=?1 AND pending_digest IS NOT NULL",
            [id],
        )?;
        if recovered {
            invalidate(&tx, id)?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(db: &StateStore, id: &str, old: &str) -> i64 {
        let token = db
            .begin_subscription_write(id, "source", old, "new", 123)
            .unwrap();
        db.finish_subscription_write(id, Some(token), false)
            .unwrap();
        token
    }

    #[test]
    fn rotation_preserves_latest_and_keeps_profiles_separate() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateStore::open(&dir.path().join("state.db")).unwrap();
        let other = save(&db, "b", "first");
        for i in 0..7 {
            save(&db, "a", &format!("item{i}"));
        }
        let versions = db.subscription_history("a", "source").unwrap().revisions;
        assert_eq!(versions.len(), 5);
        assert_eq!(
            db.subscription_revision("a", "source", versions[4].id)
                .unwrap(),
            "item2"
        );
        assert!(db.subscription_revision("a", "source", other).is_err());
        assert!(
            db.subscription_revision("a", "different", versions[0].id)
                .is_err()
        );
        let tx = db.conn.unchecked_transaction().unwrap();
        prune(&tx, "a", 10).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            db.subscription_history("a", "source")
                .unwrap()
                .revisions
                .len(),
            2
        );
        assert!(
            db.subscription_history("b", "source")
                .unwrap()
                .revisions
                .is_empty()
        );
        db.remove_profile_metadata("a").unwrap();
        assert_eq!(
            db.subscription_sources().unwrap(),
            vec![("b".to_owned(), "source".to_owned())]
        );
    }

    #[test]
    fn interrupted_write_survives_reopen_without_appearing_in_history() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.db");
        let db = StateStore::open(&file).unwrap();
        db.set_kv_meta("sub_http:a", "etag", 1).unwrap();
        let token = db
            .begin_subscription_write("a", "source", "before", "digest", 2)
            .unwrap();
        assert!(
            db.begin_subscription_write("a", "source", "again", "bad", 3)
                .is_err()
        );
        drop(db);
        let db = StateStore::open(&file).unwrap();
        assert_eq!(
            db.pending_subscription_write("a").unwrap(),
            Some(("digest".into(), "before".into()))
        );
        assert!(
            db.subscription_history("a", "source")
                .unwrap()
                .revisions
                .is_empty()
        );
        db.abort_subscription_write("a", true).unwrap();
        assert!(db.get_kv_meta("sub_http:a").unwrap().is_none());
        assert!(
            db.finish_subscription_write("a", Some(token), true)
                .is_err()
        );
        assert!(!db.subscription_paused("a").unwrap());
        assert!(db.pending_subscription_write("a").unwrap().is_none());
    }

    #[test]
    fn changed_source_never_inherits_previous_content_or_pause() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateStore::open(&dir.path().join("state.db")).unwrap();
        let old = save(&db, "a", "old");
        db.set_kv_meta("sub_http:a", "etag", 1).unwrap();
        let token = db
            .begin_subscription_write("a", "source", "new", "digest", 2)
            .unwrap();
        db.finish_subscription_write("a", Some(token), true)
            .unwrap();
        assert!(db.subscription_paused("a").unwrap());
        assert!(db.get_kv_meta("sub_http:a").unwrap().is_none());
        db.change_subscription_source("a", "another").unwrap();
        assert!(!db.subscription_paused("a").unwrap());
        assert!(db.subscription_revision("a", "source", old).is_err());
        let id = db
            .begin_subscription_write("a", "another", "old", "fresh", 3)
            .unwrap();
        db.finish_subscription_write("a", Some(id), false).unwrap();
        assert!(
            db.subscription_history("a", "another")
                .unwrap()
                .revisions
                .is_empty()
        );
        db.clear_subscription_history("a").unwrap();
        assert!(db.subscription_sources().unwrap().is_empty());
        assert_eq!(db.schema_version().unwrap(), 1);
    }
}
