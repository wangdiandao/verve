//! Pluggable application update checker targeting GitHub Releases.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::subscription::read_response_bytes_capped;

/// Default GitHub Releases API endpoint for Verve.
pub const DEFAULT_GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/wangdiandao/verve/releases/latest";

/// Default human-facing GitHub Releases page for Verve.
pub const DEFAULT_GITHUB_RELEASES_PAGE: &str = "https://github.com/wangdiandao/verve/releases";

const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_UPDATE_BODY_BYTES: usize = 1024 * 1024;
const DEFAULT_UPDATE_USER_AGENT: &str = concat!("verve/", env!("CARGO_PKG_VERSION"));

/// Result of checking for a newer Verve release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    /// Currently running application semantic version (without leading `v`).
    pub current_version: String,
    /// Latest release semantic version reported upstream (without leading `v`).
    pub latest_version: String,
    /// `true` when `latest_version` is strictly newer than `current_version`.
    pub has_update: bool,
    /// Human-clickable URL to the release page or downloads page.
    pub release_url: String,
    /// Optional Markdown/plain-text release notes summary.
    pub release_notes: Option<String>,
    /// Optional ISO-8601 publication timestamp reported by GitHub Releases.
    pub published_at: Option<String>,
}

/// Pluggable release update checker abstraction.
pub trait UpdateChecker: Send + Sync + 'static {
    /// Checks whether a newer release is available compared to `current_version`.
    fn check_latest<'a>(
        &'a self,
        current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>>;
}

/// Production [`UpdateChecker`] querying GitHub's `/releases/latest` REST API.
///
/// Reuses a lazily initialized `reqwest::Client` across checks to avoid repeatedly loading
/// TLS roots on every invocation.
#[derive(Debug, Clone)]
pub struct GitHubUpdateChecker {
    api_url: String,
    fallback_page_url: String,
    timeout: Duration,
    client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for GitHubUpdateChecker {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_GITHUB_RELEASES_URL.to_owned(),
            fallback_page_url: DEFAULT_GITHUB_RELEASES_PAGE.to_owned(),
            timeout: UPDATE_CHECK_TIMEOUT,
            client: Arc::new(OnceLock::new()),
        }
    }
}

impl GitHubUpdateChecker {
    /// Creates a [`GitHubUpdateChecker`] targeting a custom Releases API URL (useful for tests).
    pub fn with_api_url(api_url: impl Into<String>) -> Self {
        Self {
            api_url: api_url.into(),
            ..Self::default()
        }
    }

    fn http_client(&self) -> &reqwest::Client {
        self.client.get_or_init(|| {
            reqwest::Client::builder()
                .timeout(self.timeout)
                .user_agent(DEFAULT_UPDATE_USER_AGENT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
    }
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
}

impl UpdateChecker for GitHubUpdateChecker {
    fn check_latest<'a>(
        &'a self,
        current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let current = strip_v_prefix(current_version).to_owned();
            let client = self.http_client();

            let resp = client
                .get(&self.api_url)
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", format!("verve/{current}"))
                .send()
                .await
                .map_err(|err| {
                    CoreError::UpdateCheck(format!("update check request failed: {err}"))
                })?;

            // Repository with no formal GitHub Release yet (for example during 0.0.x milestones)
            // returns 404: treat as already up-to-date rather than surfacing an HTTP error.
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(UpdateCheckResult {
                    current_version: current.clone(),
                    latest_version: current,
                    has_update: false,
                    release_url: self.fallback_page_url.clone(),
                    release_notes: None,
                    published_at: None,
                });
            }

            if !resp.status().is_success() {
                return Err(CoreError::UpdateCheck(format!(
                    "update check returned HTTP {}",
                    resp.status().as_u16()
                )));
            }

            let bytes = read_response_bytes_capped(resp, MAX_UPDATE_BODY_BYTES)
                .await
                .map_err(|err| {
                    CoreError::UpdateCheck(format!("failed to read release response body: {err}"))
                })?;
            let payload: GitHubReleasePayload = serde_json::from_slice(&bytes).map_err(|err| {
                CoreError::UpdateCheck(format!("failed to parse release response JSON: {err}"))
            })?;

            let latest = strip_v_prefix(&payload.tag_name).to_owned();
            let has_update = is_newer_semver(&current, &latest);
            let release_url = payload
                .html_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| self.fallback_page_url.clone());
            let release_notes = payload.body.and_then(|body| {
                let trimmed = body.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            });

            Ok(UpdateCheckResult {
                current_version: current,
                latest_version: latest,
                has_update,
                release_url,
                release_notes,
                published_at: payload.published_at,
            })
        })
    }
}

/// Deterministic [`UpdateChecker`] returning a static result (intended for unit/UI tests).
#[derive(Debug, Clone)]
pub struct StaticUpdateChecker {
    result: UpdateCheckResult,
}

impl StaticUpdateChecker {
    /// Creates a [`StaticUpdateChecker`] that always yields `result`.
    pub fn new(result: UpdateCheckResult) -> Self {
        Self { result }
    }
}

impl UpdateChecker for StaticUpdateChecker {
    fn check_latest<'a>(
        &'a self,
        _current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        let result = self.result.clone();
        Box::pin(async move { Ok(result) })
    }
}

/// Returns `true` when semantic version `candidate` is strictly greater than `current`.
pub fn is_newer_semver(current: &str, candidate: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(cand) = parse_semver(candidate) else {
        return false;
    };
    if cand.core != cur.core {
        return cand.core > cur.core;
    }
    match (&cur.pre, &cand.pre) {
        // Stable release beats pre-release of the same core tuple.
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => false,
        (Some(cur_pre), Some(cand_pre)) => cand_pre > cur_pre,
    }
}

struct ParsedSemver<'a> {
    core: (u64, u64, u64),
    pre: Option<&'a str>,
}

fn strip_v_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

fn parse_semver(raw: &str) -> Option<ParsedSemver<'_>> {
    let stripped = strip_v_prefix(raw);
    let without_build = stripped.split('+').next().unwrap_or(stripped);
    let (core_str, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core_str.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some(ParsedSemver {
        core: (major, minor, patch),
        pre,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer_semver("0.0.4", "0.0.5"));
        assert!(is_newer_semver("0.0.5", "v0.1.0"));
        assert!(is_newer_semver("0.1.0-rc.1", "0.1.0"));
        assert!(!is_newer_semver("0.1.0", "0.1.0-rc.1"));
        assert!(!is_newer_semver("0.0.5", "0.0.5"));
        assert!(!is_newer_semver("0.0.5", "0.0.4"));
        assert!(!is_newer_semver("0.0.5", "not-a-version"));
    }
}
