//! Authorized labels are stored only as aggregates in their parent UTC buckets.
use super::{ConfigError, Connection, Range, UsagePeriod, UsageStore, counter, params};
use std::net::IpAddr;

const NAMED_LIMIT: i64 = 64;

// The empty key is reserved for unclassified and overflow traffic.
pub(super) const SCHEMA: &str = "
CREATE TABLE breakdown (
    period INTEGER NOT NULL,
    start INTEGER NOT NULL,
    dimension INTEGER NOT NULL CHECK(dimension IN (1, 2)),
    label TEXT NOT NULL,
    upload INTEGER NOT NULL CHECK(upload>=0),
    download INTEGER NOT NULL CHECK(download>=0),
    PRIMARY KEY(period,start,dimension,label),
    FOREIGN KEY(period,start) REFERENCES totals(period,start) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
";

/// Independent classifications of the same observed bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageDimension {
    /// Executable basename without its directory.
    Process = 1,
    /// ASCII DNS name without a port or trailing root dot.
    Domain = 2,
}

impl UsageDimension {
    /// Check whether this label can be stored. Map unknown or rejected labels to Other.
    pub fn accepts_label(self, label: &str) -> bool {
        if label.is_empty()
            || label.len() > 253
            || label.trim() != label
            || matches!(label, "." | "..")
            || label.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '@', '#', '%'])
            || label.chars().any(char::is_control)
            || label.parse::<IpAddr>().is_ok()
            || (label.split('.').count() == 4
                && label
                    .split('.')
                    .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
        {
            return false;
        }
        self == Self::Process
            || label.split('.').all(|part| {
                (1..=63).contains(&part.len())
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    }
}

/// A classified delta. This never changes the independently measured kernel totals.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageDetail {
    /// Classification axis.
    pub dimension: UsageDimension,
    /// An authorized basename or domain, or None for Other.
    pub label: Option<String>,
    /// Newly observed uploaded bytes.
    pub upload_bytes: u64,
    /// Newly observed downloaded bytes.
    pub download_bytes: u64,
}

/// One label within a UTC bucket of the requested dimension.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageDetailBucket {
    /// Inclusive UTC start in Unix seconds.
    pub start_unix_secs: i64,
    /// Named bucket or None for Other.
    pub label: Option<String>,
    /// Aggregated uploaded bytes.
    pub upload_bytes: u64,
    /// Aggregated downloaded bytes.
    pub download_bytes: u64,
}

pub(super) fn record(
    conn: &Connection,
    period: i64,
    start: i64,
    details: &[UsageDetail],
) -> Result<(), ConfigError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO breakdown(period,start,dimension,label,upload,download)
         VALUES (?1,?2,?3,
            CASE WHEN ?4='' OR EXISTS (
                SELECT 1 FROM breakdown WHERE period=?1 AND start=?2 AND dimension=?3 AND label=?4
            ) THEN ?4
            WHEN (SELECT count(*) FROM breakdown
                  WHERE period=?1 AND start=?2 AND dimension=?3 AND label<>'') < ?7 THEN ?4
            ELSE '' END, ?5, ?6)
         ON CONFLICT(period,start,dimension,label) DO UPDATE SET
            upload=upload+excluded.upload, download=download+excluded.download",
    )?;
    for item in details {
        let label = match item.label.as_deref() {
            Some(label) if !item.dimension.accepts_label(label) => {
                return Err(ConfigError::InvalidField {
                    field: "usage.label",
                    value: "[redacted]".into(),
                    reason: "expected a process basename or DNS name".into(),
                });
            }
            Some(s) if item.dimension == UsageDimension::Domain => s.to_ascii_lowercase(),
            Some(s) => s.to_owned(),
            None => String::new(),
        };
        stmt.execute(params![
            period,
            start,
            item.dimension as i64,
            label,
            counter(item.upload_bytes)?,
            counter(item.download_bytes)?,
            NAMED_LIMIT
        ])?;
    }
    Ok(())
}

impl UsageStore {
    /// Query a single dimension in chronological order, then by label, in a half-open range.
    pub fn query_details(
        &self,
        period: UsagePeriod,
        range: Range<i64>,
        dimension: UsageDimension,
    ) -> Result<Vec<UsageDetailBucket>, ConfigError> {
        let mut stmt = self.conn.prepare(
            "SELECT start,NULLIF(label,''),upload,download FROM breakdown
             WHERE period=?1 AND start>=?2 AND start<?3 AND dimension=?4 ORDER BY start,label",
        )?;
        let rows = stmt.query_map(
            [period.seconds(), range.start, range.end, dimension as i64],
            |row| {
                Ok(UsageDetailBucket {
                    start_unix_secs: row.get(0)?,
                    label: row.get(1)?,
                    upload_bytes: crate::state::sql_i64_to_u64(2, row.get(2)?)?,
                    download_bytes: crate::state::sql_i64_to_u64(3, row.get(3)?)?,
                })
            },
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
