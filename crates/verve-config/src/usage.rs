//! Opt-in UTC traffic totals. The caller owns the clock and the single writer.
use std::{ops::Range, time::Duration};

use crate::{ConfigError, ConfigManager, SchemaDomain};
use rusqlite::{Connection, TransactionBehavior, params};

mod details;
pub use details::{UsageDetail, UsageDetailBucket, UsageDimension};

const VERSION: u32 = 2;
const CAP_BYTES: i64 = 100 * 1024 * 1024;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const SCHEMA: &str = "
CREATE TABLE retention (
    id INTEGER PRIMARY KEY CHECK (id=1),
    token BLOB NOT NULL CHECK(length(token)=16),
    first_hour INTEGER NOT NULL,
    first_day INTEGER NOT NULL
) STRICT;
INSERT INTO retention VALUES(1, randomblob(16), 0, 0);
CREATE TABLE receipts (
    session BLOB NOT NULL,
    generation BLOB NOT NULL,
    sequence BLOB NOT NULL,
    day INTEGER NOT NULL,
    PRIMARY KEY(session, generation, sequence)
) STRICT, WITHOUT ROWID;
CREATE INDEX receipts_day ON receipts(day);
CREATE TABLE totals (
    period INTEGER NOT NULL,
    start INTEGER NOT NULL,
    upload INTEGER NOT NULL CHECK(upload>=0),
    download INTEGER NOT NULL CHECK(download>=0),
    gaps INTEGER NOT NULL CHECK(gaps>=0),
    PRIMARY KEY(period,start)
) STRICT, WITHOUT ROWID;
";

/// Identifies the current history generation. Capture this before queueing a batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsageToken([u8; 16]);

/// Aggregate deltas for one observation. Retries must preserve every field.
#[derive(Clone, Copy, Debug)]
pub struct UsageBatch {
    /// Generation in effect when the data was collected.
    pub token: UsageToken,
    /// Unique identifier for this recording session.
    pub session_id: u128,
    /// Increments when a session restarts the kernel.
    pub kernel_generation: u64,
    /// Unique batch number within a session and kernel generation.
    pub sequence: u64,
    /// UTC observation time in Unix seconds.
    pub observed_at_unix_secs: i64,
    /// Newly uploaded bytes, excluding previously reported traffic.
    pub upload_bytes: u64,
    /// Newly downloaded bytes, excluding previously reported traffic.
    pub download_bytes: u64,
    /// Interruptions observed in this interval.
    pub gaps: u64,
}

/// Outcome of a committed transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageWrite {
    /// Updated all applicable totals.
    Recorded,
    /// This batch already contributed to the totals.
    Duplicate,
    /// The observation predates the retained days.
    Expired,
    /// History was cleared after the observation was queued.
    Cleared,
}

/// Width of a UTC time bucket.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsagePeriod {
    /// An hour beginning at minute zero.
    Hour,
    /// A day beginning at midnight.
    Day,
}

impl UsagePeriod {
    fn seconds(self) -> i64 {
        match self {
            Self::Hour => HOUR,
            Self::Day => DAY,
        }
    }
}

/// Persisted totals in one UTC interval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsageBucket {
    /// Inclusive UTC start in Unix seconds.
    pub start_unix_secs: i64,
    /// Total bytes uploaded.
    pub upload_bytes: u64,
    /// Total bytes downloaded.
    pub download_bytes: u64,
    /// Number of interruptions during this interval.
    pub gaps: u64,
}

/// Separate local SQLite history for the background recorder.
pub struct UsageStore {
    conn: Connection,
}

impl ConfigManager {
    /// Explicitly open or create the local usage history and apply retention.
    pub fn open_usage_store(&self, now_unix_secs: i64) -> Result<UsageStore, ConfigError> {
        let mut conn = Connection::open(self.root_dir().join(SchemaDomain::UsageDb.as_str()))?;
        conn.busy_timeout(Duration::from_millis(250))?;
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
        conn.pragma_update(None, "max_page_count", CAP_BYTES / page_size)?;
        conn.pragma_update(None, "secure_delete", true)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if found > VERSION {
            return Err(ConfigError::UnsupportedSchemaVersion {
                domain: SchemaDomain::UsageDb,
                found,
                max_supported: VERSION,
            });
        }
        if found == 0 {
            tx.execute_batch(SCHEMA)?;
        }
        if found < 2 {
            tx.execute_batch(details::SCHEMA)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        retain(&tx, now_unix_secs)?;
        tx.commit()?;
        Ok(UsageStore { conn })
    }
}

struct Retention {
    token: UsageToken,
    hour: i64,
    day: i64,
}

fn counter(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))
}

fn check_time(value: i64) -> Result<(), ConfigError> {
    if value < 0 {
        return Err(ConfigError::InvalidField {
            field: "usage.unix_secs",
            value: value.to_string(),
            reason: "expected a nonnegative timestamp".into(),
        });
    }
    Ok(())
}

fn retain(conn: &Connection, now: i64) -> Result<Retention, ConfigError> {
    check_time(now)?;
    let mut limits = conn.query_row(
        "SELECT token,first_hour,first_day FROM retention WHERE id=1",
        [],
        |row| {
            Ok(Retention {
                token: UsageToken(row.get(0)?),
                hour: row.get(1)?,
                day: row.get(2)?,
            })
        },
    )?;
    let hour = (now / HOUR - 167) * HOUR;
    let day = (now / DAY - 89) * DAY;
    if hour > limits.hour || day > limits.day {
        if day > limits.day {
            conn.execute("DELETE FROM receipts WHERE day<?1", [day])?;
            conn.execute(
                "DELETE FROM totals WHERE period=?1 AND start<?2",
                [DAY, day],
            )?;
            limits.day = day;
        }
        if hour > limits.hour {
            conn.execute(
                "DELETE FROM totals WHERE period=?1 AND start<?2",
                [HOUR, hour],
            )?;
            limits.hour = hour;
        }
        conn.execute(
            "UPDATE retention SET first_hour=?1,first_day=?2 WHERE id=1",
            [limits.hour, limits.day],
        )?;
    }
    Ok(limits)
}

impl UsageStore {
    /// Fetch the token to attach to newly collected data.
    pub fn token(&self) -> Result<UsageToken, ConfigError> {
        Ok(UsageToken(self.conn.query_row(
            "SELECT token FROM retention WHERE id=1",
            [],
            |row| row.get(0),
        )?))
    }

    /// Drop expired history. The cutoffs never retreat if the clock moves backwards.
    pub fn prune(&mut self, now_unix_secs: i64) -> Result<(), ConfigError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        retain(&tx, now_unix_secs)?;
        tx.commit()?;
        Ok(())
    }

    /// Remove all observations and invalidate previously issued tokens atomically.
    pub fn clear(&mut self) -> Result<UsageToken, ConfigError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("DELETE FROM receipts; DELETE FROM totals;")?;
        let token = tx.query_row(
            "UPDATE retention SET token=randomblob(16) WHERE id=1 RETURNING token",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(UsageToken(token))
    }

    /// Atomically apply a delta once, allowing late batches in either retained interval.
    pub fn record(
        &mut self,
        batch: &UsageBatch,
        now_unix_secs: i64,
    ) -> Result<UsageWrite, ConfigError> {
        self.record_with_details(batch, &[], now_unix_secs)
    }

    /// Apply totals and authorized breakdowns under one receipt and clear token.
    /// Retries must supply the same details. A rejected label rolls back the batch.
    pub fn record_with_details(
        &mut self,
        batch: &UsageBatch,
        details: &[UsageDetail],
        now_unix_secs: i64,
    ) -> Result<UsageWrite, ConfigError> {
        let time = batch.observed_at_unix_secs;
        check_time(time)?;
        if time > now_unix_secs {
            return Err(ConfigError::InvalidField {
                field: "usage.observed_at_unix_secs",
                value: time.to_string(),
                reason: "observation exceeds the supplied clock".into(),
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let limits = retain(&tx, now_unix_secs)?;
        let outcome = if limits.token != batch.token {
            UsageWrite::Cleared
        } else if time < limits.day {
            UsageWrite::Expired
        } else if tx.execute(
            "INSERT INTO receipts(session,generation,sequence,day) VALUES(?1,?2,?3,?4)
             ON CONFLICT(session,generation,sequence) DO NOTHING",
            params![
                batch.session_id.to_be_bytes(),
                batch.kernel_generation.to_be_bytes(),
                batch.sequence.to_be_bytes(),
                time / DAY * DAY
            ],
        )? == 0
        {
            UsageWrite::Duplicate
        } else {
            for (period, cutoff) in [(HOUR, limits.hour), (DAY, limits.day)] {
                if time >= cutoff {
                    tx.execute(
                        "INSERT INTO totals(period,start,upload,download,gaps) VALUES(?1,?2,?3,?4,?5)
                         ON CONFLICT(period,start) DO UPDATE SET upload=upload+excluded.upload,
                         download=download+excluded.download, gaps=gaps+excluded.gaps",
                        params![
                            period, time / period * period,
                            counter(batch.upload_bytes)?,
                            counter(batch.download_bytes)?,
                            counter(batch.gaps)?
                        ],
                    )?;
                    if !details.is_empty() {
                        details::record(&tx, period, time / period * period, details)?;
                    }
                }
            }
            UsageWrite::Recorded
        };
        tx.commit()?;
        Ok(outcome)
    }

    /// Read buckets in chronological order by start timestamp in `range`.
    pub fn query(
        &self,
        period: UsagePeriod,
        range: Range<i64>,
    ) -> Result<Vec<UsageBucket>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT start,upload,download,gaps FROM totals
            WHERE period=?1 AND start>=?2 AND start<?3 ORDER BY start",
        )?;
        let rows = stmt.query_map([period.seconds(), range.start, range.end], |row| {
            Ok(UsageBucket {
                start_unix_secs: row.get(0)?,
                upload_bytes: crate::state::sql_i64_to_u64(1, row.get(1)?)?,
                download_bytes: crate::state::sql_i64_to_u64(2, row.get(2)?)?,
                gaps: crate::state::sql_i64_to_u64(3, row.get(3)?)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_database_rolls_back_and_preserves_retry() {
        let dir = tempfile::tempdir().unwrap();
        let manager = ConfigManager::open(dir.path()).unwrap();
        let mut store = manager.open_usage_store(0).unwrap();
        let pragma = |name| {
            store
                .conn
                .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let page_size = pragma("page_size");
        let capacity = pragma("max_page_count");
        assert_eq!(capacity * page_size, CAP_BYTES);
        store
            .conn
            .pragma_update(None, "max_page_count", pragma("page_count"))
            .unwrap();

        let mut batch = UsageBatch {
            token: store.token().unwrap(),
            session_id: 1,
            kernel_generation: 1,
            sequence: 0,
            observed_at_unix_secs: 0,
            upload_bytes: 1,
            download_bytes: 0,
            gaps: 0,
        };
        loop {
            match store.record(&batch, 0) {
                Ok(UsageWrite::Recorded) => batch.sequence += 1,
                Err(ConfigError::Sqlite(rusqlite::Error::SqliteFailure(err, _)))
                    if err.code == rusqlite::ErrorCode::DiskFull =>
                {
                    break;
                }
                other => panic!("unexpected write result {other:?}"),
            }
            assert!(batch.sequence < page_size as u64);
        }
        store
            .conn
            .pragma_update(None, "max_page_count", capacity)
            .unwrap();
        assert_eq!(store.record(&batch, 0).unwrap(), UsageWrite::Recorded);
        assert_eq!(store.record(&batch, 0).unwrap(), UsageWrite::Duplicate);
        for period in [UsagePeriod::Hour, UsagePeriod::Day] {
            assert_eq!(
                store.query(period, 0..1).unwrap()[0].upload_bytes,
                batch.sequence + 1
            );
        }
    }
}
