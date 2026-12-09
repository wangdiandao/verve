//! Shared pure profile quota and expiration classification helpers.
//!
//! Unifies subscription usage and expiry rules across `overview` and `profiles` so
//! non-positive timestamps (including `Some(0)`) consistently classify as [`ProfileExpiryStatus::Never`].

use std::time::{SystemTime, UNIX_EPOCH};

use verve_core::config::ProfileUsage;
use verve_ui_kit::format_unix_date;

/// Computed traffic quota summary for a subscription profile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuotaSummary {
    /// Total consumed traffic (`upload_bytes + download_bytes`, saturating).
    pub used_bytes: u64,
    /// Optional total quota reported by the subscription provider.
    pub total_bytes: Option<u64>,
    /// Clamped progress fraction (`0.0..=1.0`) when `total_bytes > 0`.
    pub progress: Option<f32>,
    /// Rounded whole percentage (`0..=100`) when `total_bytes > 0`.
    pub percent: Option<u8>,
}

/// Resolved expiration state of a subscription profile relative to the current timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileExpiryStatus {
    /// Subscription has no expiration timestamp (or non-positive sentinel such as `Some(0)`).
    Never,
    /// Subscription expires on the formatted local date (`YYYY-MM-DD`).
    Valid(String),
    /// Subscription already expired on the formatted local date (`YYYY-MM-DD`).
    Expired(String),
}

/// Computes used bytes, clamped progress fraction (`0.0..=1.0`), and whole percentage from [`ProfileUsage`].
#[must_use]
pub fn compute_quota_summary(usage: &ProfileUsage) -> QuotaSummary {
    let used_bytes = usage.upload_bytes.saturating_add(usage.download_bytes);
    match usage.total_bytes {
        Some(total) if total > 0 => {
            let ratio = (used_bytes as f64 / total as f64).clamp(0.0, 1.0);
            let progress = ratio as f32;
            let percent = (ratio * 100.0).round().clamp(0.0, 100.0) as u8;
            QuotaSummary {
                used_bytes,
                total_bytes: Some(total),
                progress: Some(progress),
                percent: Some(percent),
            }
        }
        total_bytes => QuotaSummary {
            used_bytes,
            total_bytes,
            progress: None,
            percent: None,
        },
    }
}

/// Resolves a subscription expiration timestamp against `now_unix_secs` into a displayable status.
#[must_use]
pub fn resolve_profile_expiry(
    expire_unix_secs: Option<i64>,
    now_unix_secs: i64,
) -> ProfileExpiryStatus {
    match expire_unix_secs {
        None => ProfileExpiryStatus::Never,
        Some(ts) if ts <= 0 => ProfileExpiryStatus::Never,
        Some(ts) if ts <= now_unix_secs => ProfileExpiryStatus::Expired(format_unix_date(ts)),
        Some(ts) => ProfileExpiryStatus::Valid(format_unix_date(ts)),
    }
}

/// Returns the current wall-clock Unix timestamp in seconds.
#[must_use]
pub(crate) fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_summary_computes_and_clamps_progress() {
        let normal = ProfileUsage {
            profile_id: "p1".into(),
            upload_bytes: 256,
            download_bytes: 768,
            total_bytes: Some(2_048),
            expire_unix_secs: None,
            updated_at_unix_secs: 0,
        };
        let summary = compute_quota_summary(&normal);
        assert_eq!(summary.used_bytes, 1_024);
        assert_eq!(summary.total_bytes, Some(2_048));
        assert_eq!(summary.progress, Some(0.5));
        assert_eq!(summary.percent, Some(50));

        let over = ProfileUsage {
            profile_id: "p2".into(),
            upload_bytes: 3_000,
            download_bytes: 2_000,
            total_bytes: Some(4_000),
            expire_unix_secs: None,
            updated_at_unix_secs: 0,
        };
        let over_summary = compute_quota_summary(&over);
        assert_eq!(over_summary.used_bytes, 5_000);
        assert_eq!(over_summary.progress, Some(1.0));
        assert_eq!(over_summary.percent, Some(100));

        let unlimited = ProfileUsage {
            profile_id: "p3".into(),
            upload_bytes: 100,
            download_bytes: 200,
            total_bytes: Some(0),
            expire_unix_secs: None,
            updated_at_unix_secs: 0,
        };
        assert_eq!(compute_quota_summary(&unlimited).progress, None);
        assert_eq!(compute_quota_summary(&unlimited).percent, None);
    }

    #[test]
    fn resolves_profile_expiry_never_valid_and_expired() {
        let now = 1_795_680_300;
        assert_eq!(
            resolve_profile_expiry(None, now),
            ProfileExpiryStatus::Never
        );
        assert_eq!(
            resolve_profile_expiry(Some(0), now),
            ProfileExpiryStatus::Never
        );
        assert_eq!(
            resolve_profile_expiry(Some(-100), now),
            ProfileExpiryStatus::Never
        );
        assert_eq!(
            resolve_profile_expiry(Some(1_709_251_199), now),
            ProfileExpiryStatus::Expired(format_unix_date(1_709_251_199))
        );
        assert_eq!(
            resolve_profile_expiry(Some(1_800_000_000), now),
            ProfileExpiryStatus::Valid(format_unix_date(1_800_000_000))
        );
    }
}
