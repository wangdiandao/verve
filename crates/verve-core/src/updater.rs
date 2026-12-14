//! Pluggable application update checker, streaming NSIS installer downloader with SHA-256
//! verification, and Windows NSIS installer launcher targeting GitHub Releases.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::http::{format_reqwest_error, send_get_with_proxy_fallback};
use crate::subscription::{ProxyCredentials, read_response_bytes_capped};

/// Canonical GitHub repository URL for Verve.
pub const DEFAULT_GITHUB_REPO_URL: &str = "https://github.com/wangdiandao/verve";

/// Default GitHub Releases API endpoint for Verve.
pub const DEFAULT_GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/wangdiandao/verve/releases/latest";

/// Default human-facing GitHub Releases page for Verve.
pub const DEFAULT_GITHUB_RELEASES_PAGE: &str = "https://github.com/wangdiandao/verve/releases";

const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const UPDATE_DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const UPDATE_CHECKSUM_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_UPDATE_BODY_BYTES: usize = 1024 * 1024;
const MAX_CHECKSUM_BODY_BYTES: usize = 256 * 1024;
/// Upper safety cap for downloaded installer binaries (512 MiB).
pub const MAX_INSTALLER_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_UPDATE_USER_AGENT: &str = concat!("verve/", env!("CARGO_PKG_VERSION"));
static PART_FILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Downloadable installer asset resolved from an upstream GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAsset {
    /// Original release asset file name (for example `Verve-0.1.0-windows-x64-setup.exe`).
    pub name: String,
    /// Direct download URL for the installer binary.
    pub download_url: String,
    /// Optional content size in bytes reported by GitHub Releases.
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Optional expected lowercase SHA-256 hex digest (from GitHub asset digest metadata).
    #[serde(default)]
    pub sha256: Option<String>,
    /// Optional URL to a sibling `.sha256` or `SHA256SUMS.txt` checksum manifest asset.
    #[serde(default)]
    pub checksum_url: Option<String>,
}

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
    /// Optional Markdown/plain-text release notes (CHANGELOG).
    pub release_notes: Option<String>,
    /// Optional ISO-8601 publication timestamp reported by GitHub Releases.
    pub published_at: Option<String>,
    /// Optional matched native Windows NSIS installer asset for one-click in-app updates.
    #[serde(default)]
    pub installer_asset: Option<UpdateAsset>,
}

/// Streaming download progress sample emitted during installer downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateProgress {
    /// Number of bytes written to disk so far.
    pub downloaded_bytes: u64,
    /// Expected total bytes from HTTP `Content-Length` or release metadata, if known.
    pub total_bytes: Option<u64>,
}

/// Lifecycle stage of the in-app updater published inside [`crate::RuntimeSlice`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum UpdateStage {
    /// No check has completed yet in this session.
    #[default]
    Idle,
    /// Release check HTTP request is currently in flight.
    Checking,
    /// Running version is already equal to or newer than the latest release.
    UpToDate,
    /// A newer release is available and awaiting user action.
    Available,
    /// Currently downloading the matched Windows NSIS installer.
    Downloading {
        /// Bytes downloaded so far.
        downloaded_bytes: u64,
        /// Expected total bytes, if known.
        total_bytes: Option<u64>,
    },
    /// Download finished; verifying SHA-256 integrity.
    Verifying,
    /// Installer has been downloaded and verified and is ready to launch.
    ReadyToInstall {
        /// Local filesystem path to the verified NSIS installer `.exe`.
        installer_path: PathBuf,
    },
    /// Native NSIS installer has been launched and the application is handing off.
    Installing,
    /// Checking, downloading, verifying, or launching the update failed.
    Failed {
        /// Human-readable error detail.
        message: String,
    },
}

impl UpdateStage {
    /// Returns `true` while an installer is being downloaded, verified, waiting to be launched,
    /// or handed off to the installer, so background checks must not replace the stage.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. }
                | Self::Verifying
                | Self::ReadyToInstall { .. }
                | Self::Installing
        )
    }
}

/// Aggregate updater state projected into [`crate::RuntimeSlice::update`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateRuntimeState {
    /// Current updater lifecycle stage.
    pub stage: UpdateStage,
    /// Most recent release check payload, if any check has succeeded.
    pub latest: Option<UpdateCheckResult>,
    /// Unix timestamp (seconds) of the last completed check attempt.
    pub last_checked_unix_secs: Option<i64>,
    /// `true` when the latest check was triggered automatically on startup rather than manually.
    pub triggered_automatically: bool,
}

impl UpdateRuntimeState {
    /// Returns the local verified installer path if the updater is in [`UpdateStage::ReadyToInstall`].
    pub fn ready_installer_path(&self) -> Option<&Path> {
        match &self.stage {
            UpdateStage::ReadyToInstall { installer_path } => Some(installer_path.as_path()),
            _ => None,
        }
    }
}

/// Pluggable release update checker abstraction.
pub trait UpdateChecker: Send + Sync + 'static {
    /// Checks whether a newer release is available compared to `current_version`.
    fn check_latest<'a>(
        &'a self,
        current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>>;

    /// Checks whether a newer release is available, optionally preferring the running local kernel
    /// proxy (`http://127.0.0.1:<port>` + optional Basic auth) before falling back to OS proxy and
    /// direct connections.
    fn check_latest_with_proxy<'a>(
        &'a self,
        current_version: &'a str,
        _kernel_proxy: Option<(String, Option<ProxyCredentials>)>,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        self.check_latest(current_version)
    }
}

/// Callback invoked periodically while downloading an installer asset.
pub type UpdateDownloadProgressFn = Arc<dyn Fn(UpdateProgress) + Send + Sync>;

/// Pluggable installer binary downloader & SHA-256 verifier.
pub trait UpdateDownloader: Send + Sync + 'static {
    /// Downloads and verifies `asset` into `dest_dir`, returning the verified local file path.
    fn download_installer<'a>(
        &'a self,
        asset: &'a UpdateAsset,
        dest_dir: &'a Path,
        cancel: CancellationToken,
        on_progress: UpdateDownloadProgressFn,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>>;

    /// Downloads and verifies `asset` into `dest_dir`, optionally preferring the running local
    /// kernel proxy before falling back to OS proxy and direct connections.
    fn download_installer_with_proxy<'a>(
        &'a self,
        asset: &'a UpdateAsset,
        dest_dir: &'a Path,
        cancel: CancellationToken,
        on_progress: UpdateDownloadProgressFn,
        _kernel_proxy: Option<(String, Option<ProxyCredentials>)>,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>> {
        self.download_installer(asset, dest_dir, cancel, on_progress)
    }
}

/// Pluggable native installer launcher (locked to Windows NSIS in production).
pub trait UpdateInstaller: Send + Sync + 'static {
    /// Launches the downloaded and verified installer at `installer_path`.
    fn launch_installer(&self, installer_path: &Path) -> Result<(), CoreError>;
}

/// Raw GitHub Release asset metadata deserialized from the Releases REST API.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubReleaseAsset {
    /// Release asset file name.
    pub name: String,
    /// Direct browser download URL.
    pub browser_download_url: String,
    /// File size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
    /// Optional digest string returned by GitHub (for example `"sha256:..."`).
    #[serde(default)]
    pub digest: Option<String>,
}

/// Production [`UpdateChecker`] querying GitHub's `/releases/latest` REST API.
///
/// Builds a fresh `reqwest::Client` per check so dynamic OS/local proxy changes are always
/// respected instead of freezing the proxy configuration that existed at boot time, falling back
/// to a direct `.no_proxy()` request if the system-proxy attempt fails to connect.
#[derive(Debug, Clone)]
pub struct GitHubUpdateChecker {
    api_url: String,
    fallback_page_url: String,
    timeout: Duration,
}

impl Default for GitHubUpdateChecker {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_GITHUB_RELEASES_URL.to_owned(),
            fallback_page_url: DEFAULT_GITHUB_RELEASES_PAGE.to_owned(),
            timeout: UPDATE_CHECK_TIMEOUT,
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
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

impl UpdateChecker for GitHubUpdateChecker {
    fn check_latest<'a>(
        &'a self,
        current_version: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        self.check_latest_with_proxy(current_version, None)
    }

    fn check_latest_with_proxy<'a>(
        &'a self,
        current_version: &'a str,
        kernel_proxy: Option<(String, Option<ProxyCredentials>)>,
    ) -> Pin<Box<dyn Future<Output = Result<UpdateCheckResult, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let current = strip_v_prefix(current_version).to_owned();
            let user_agent = format!("verve/{current}");

            let proxy_ref = kernel_proxy
                .as_ref()
                .map(|(url, auth)| (url.as_str(), auth.as_ref()));
            let resp = send_get_with_proxy_fallback(
                &self.api_url,
                &user_agent,
                Some(self.timeout),
                None,
                &[("Accept", "application/vnd.github+json")],
                proxy_ref,
            )
            .await
            .map_err(|err| {
                CoreError::UpdateCheck(format!(
                    "update check request failed: {}",
                    format_reqwest_error(err)
                ))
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
                    installer_asset: None,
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
            // Only non-portable Windows builds can run the NSIS `.exe` installer; portable copies
            // and macOS/Linux builds fall back to opening the release page.
            let installer_asset = if cfg!(windows) && !verve_config::is_portable_install() {
                select_windows_nsis_asset(&payload.assets, std::env::consts::ARCH)
            } else {
                None
            };

            Ok(UpdateCheckResult {
                current_version: current,
                latest_version: latest,
                has_update,
                release_url,
                release_notes,
                published_at: payload.published_at,
                installer_asset,
            })
        })
    }
}

/// Production [`UpdateDownloader`] streaming installer binaries via `reqwest` with incremental
/// SHA-256 verification and atomic `.part` -> final rename.
///
/// Builds a fresh `reqwest::Client` per download so current local kernel proxy and OS proxy state
/// are respected instead of freezing whatever proxy existed at boot time, falling back to
/// `.no_proxy()` on connect error.
#[derive(Debug, Clone, Default)]
pub struct ReqwestUpdateDownloader;

impl ReqwestUpdateDownloader {
    async fn send_get_with_fallback(
        &self,
        url: &str,
        timeout: Option<Duration>,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        send_get_with_proxy_fallback(
            url,
            DEFAULT_UPDATE_USER_AGENT,
            timeout,
            Some(UPDATE_DOWNLOAD_CONNECT_TIMEOUT),
            &[],
            kernel_proxy,
        )
        .await
    }

    /// Resolves the mandatory expected SHA-256 digest for `asset`.
    ///
    /// Prefers the GitHub asset `digest` metadata and falls back to a sibling `.sha256` /
    /// `SHA256SUMS.txt` manifest. Returns an error when neither source is available so an
    /// unverifiable installer is never downloaded or launched.
    async fn resolve_expected_sha256(
        &self,
        asset: &UpdateAsset,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
    ) -> Result<String, CoreError> {
        if let Some(ref digest) = asset.sha256
            && let Some(clean) = normalize_sha256_hex(digest)
        {
            return Ok(clean);
        }

        let Some(ref checksum_url) = asset.checksum_url else {
            return Err(CoreError::UpdateCheck(format!(
                "release asset `{}` has no SHA-256 digest or checksum file; refusing to download an unverifiable installer",
                asset.name
            )));
        };
        validate_download_url(checksum_url)?;

        let resp = self
            .send_get_with_fallback(checksum_url, Some(UPDATE_CHECKSUM_TIMEOUT), kernel_proxy)
            .await
            .map_err(|err| {
                CoreError::UpdateCheck(format!(
                    "failed to download checksum manifest: {}",
                    format_reqwest_error(err)
                ))
            })?;
        if !resp.status().is_success() {
            return Err(CoreError::UpdateCheck(format!(
                "checksum manifest request returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let bytes = read_response_bytes_capped(resp, MAX_CHECKSUM_BODY_BYTES)
            .await
            .map_err(|err| {
                CoreError::UpdateCheck(format!("failed to read checksum manifest: {err}"))
            })?;
        let text = String::from_utf8_lossy(&bytes);
        parse_sha256_manifest(&text, &asset.name).ok_or_else(|| {
            CoreError::UpdateCheck(format!(
                "checksum manifest did not contain a valid SHA-256 entry for `{}`",
                asset.name
            ))
        })
    }
}

impl UpdateDownloader for ReqwestUpdateDownloader {
    fn download_installer<'a>(
        &'a self,
        asset: &'a UpdateAsset,
        dest_dir: &'a Path,
        cancel: CancellationToken,
        on_progress: UpdateDownloadProgressFn,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>> {
        self.download_installer_with_proxy(asset, dest_dir, cancel, on_progress, None)
    }

    fn download_installer_with_proxy<'a>(
        &'a self,
        asset: &'a UpdateAsset,
        dest_dir: &'a Path,
        cancel: CancellationToken,
        on_progress: UpdateDownloadProgressFn,
        kernel_proxy: Option<(String, Option<ProxyCredentials>)>,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            validate_download_url(&asset.download_url)?;
            let safe_name = sanitize_asset_file_name(&asset.name)?;
            tokio::fs::create_dir_all(dest_dir).await.map_err(|err| {
                CoreError::UpdateCheck(format!(
                    "failed to create update directory `{}`: {err}",
                    dest_dir.display()
                ))
            })?;

            let proxy_ref = kernel_proxy
                .as_ref()
                .map(|(url, auth)| (url.as_str(), auth.as_ref()));
            let expected_sha256 = self.resolve_expected_sha256(asset, proxy_ref).await?;
            let final_path = dest_dir.join(&safe_name);
            let part_seq = PART_FILE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let part_path = dest_dir.join(format!(
                "{safe_name}.{}-{part_seq}.part",
                std::process::id()
            ));

            if cancel.is_cancelled() {
                return Err(CoreError::UpdateCheck("update download cancelled".into()));
            }

            let mut resp = self
                .send_get_with_fallback(&asset.download_url, None, proxy_ref)
                .await
                .map_err(|err| {
                    CoreError::UpdateCheck(format!(
                        "installer download request failed: {}",
                        format_reqwest_error(err)
                    ))
                })?;

            if !resp.status().is_success() {
                return Err(CoreError::UpdateCheck(format!(
                    "installer download returned HTTP {}",
                    resp.status().as_u16()
                )));
            }

            let total_bytes = resp.content_length().or(asset.size_bytes);
            if let Some(total) = total_bytes
                && total > MAX_INSTALLER_DOWNLOAD_BYTES
            {
                return Err(CoreError::UpdateCheck(format!(
                    "installer size {total} bytes exceeds safety limit of {MAX_INSTALLER_DOWNLOAD_BYTES} bytes"
                )));
            }

            let mut file = tokio::fs::File::create(&part_path).await.map_err(|err| {
                CoreError::UpdateCheck(format!(
                    "failed to create staging installer file `{}`: {err}",
                    part_path.display()
                ))
            })?;

            let mut hasher = Sha256::new();
            let mut downloaded: u64 = 0;
            let mut last_emit = Instant::now();
            on_progress(UpdateProgress {
                downloaded_bytes: 0,
                total_bytes,
            });

            let stream_result: Result<(), CoreError> = async {
                loop {
                    let next_chunk = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(CoreError::UpdateCheck("update download cancelled".into()));
                        }
                        chunk = resp.chunk() => chunk,
                    };

                    let chunk = next_chunk.map_err(|err| {
                        CoreError::UpdateCheck(format!(
                            "installer stream read failed: {}",
                            format_reqwest_error(err)
                        ))
                    })?;
                    let Some(bytes) = chunk else {
                        break;
                    };

                    downloaded = downloaded.saturating_add(bytes.len() as u64);
                    if downloaded > MAX_INSTALLER_DOWNLOAD_BYTES {
                        return Err(CoreError::UpdateCheck(format!(
                            "installer download exceeded safety limit of {MAX_INSTALLER_DOWNLOAD_BYTES} bytes"
                        )));
                    }

                    file.write_all(&bytes).await.map_err(|err| {
                        CoreError::UpdateCheck(format!("failed to write installer chunk: {err}"))
                    })?;
                    hasher.update(&bytes);

                    if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                        last_emit = Instant::now();
                        on_progress(UpdateProgress {
                            downloaded_bytes: downloaded,
                            total_bytes,
                        });
                    }
                }

                file.flush().await.map_err(|err| {
                    CoreError::UpdateCheck(format!("failed to flush installer file: {err}"))
                })?;
                file.sync_all().await.map_err(|err| {
                    CoreError::UpdateCheck(format!("failed to sync installer file: {err}"))
                })?;
                Ok(())
            }
            .await;

            drop(file);
            if let Err(err) = stream_result {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(err);
            }

            on_progress(UpdateProgress {
                downloaded_bytes: downloaded,
                total_bytes: total_bytes.or(Some(downloaded)),
            });

            let actual = format_sha256_hex(&hasher.finalize());
            if !actual.eq_ignore_ascii_case(&expected_sha256) {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(CoreError::UpdateCheck(format!(
                    "installer SHA-256 mismatch: expected {expected_sha256}, got {actual}"
                )));
            }

            if cancel.is_cancelled() {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(CoreError::UpdateCheck("update download cancelled".into()));
            }

            if tokio::fs::try_exists(&final_path).await.unwrap_or(false) {
                let _ = tokio::fs::remove_file(&final_path).await;
            }
            tokio::fs::rename(&part_path, &final_path)
                .await
                .map_err(|err| {
                    CoreError::UpdateCheck(format!(
                        "failed to finalize downloaded installer `{}`: {err}",
                        final_path.display()
                    ))
                })?;

            Ok(final_path)
        })
    }
}

/// Production [`UpdateInstaller`] invoking the downloaded Windows NSIS setup executable
/// silently (`/S`) with `/VERVE_LAUNCH=1` via [`verve_sys::launch_installer`], so the installer
/// upgrades in place and relaunches Verve as the signed-in user, as Clash Verge Rev does.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsNsisInstaller;

impl UpdateInstaller for WindowsNsisInstaller {
    fn launch_installer(&self, installer_path: &Path) -> Result<(), CoreError> {
        if verve_config::is_portable_install() {
            return Err(CoreError::UpdateCheck(
                "portable copies are updated by downloading the new portable archive; refusing to run the installer"
                    .into(),
            ));
        }
        if !installer_path.is_file() {
            return Err(CoreError::UpdateCheck(format!(
                "downloaded installer not found at `{}`",
                installer_path.display()
            )));
        }
        #[cfg(windows)]
        {
            let is_exe = installer_path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
            if !is_exe {
                return Err(CoreError::UpdateCheck(format!(
                    "refusing to launch non-NSIS installer file `{}`",
                    installer_path.display()
                )));
            }
        }
        verve_sys::launch_installer(installer_path, &["/S", "/VERVE_LAUNCH=1"]).map_err(|err| {
            CoreError::UpdateCheck(format!("failed to launch NSIS installer: {err}"))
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

/// Deterministic [`UpdateDownloader`] writing fixed bytes into `dest_dir` (for tests).
#[derive(Debug, Clone)]
pub struct StaticUpdateDownloader {
    payload: Vec<u8>,
    delay: Duration,
}

impl StaticUpdateDownloader {
    /// Creates a [`StaticUpdateDownloader`] emitting `payload`.
    pub fn new(payload: impl Into<Vec<u8>>) -> Self {
        Self {
            payload: payload.into(),
            delay: Duration::ZERO,
        }
    }

    /// Adds an artificial delay before completing (useful for testing download cancellation).
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

impl UpdateDownloader for StaticUpdateDownloader {
    fn download_installer<'a>(
        &'a self,
        asset: &'a UpdateAsset,
        dest_dir: &'a Path,
        cancel: CancellationToken,
        on_progress: UpdateDownloadProgressFn,
    ) -> Pin<Box<dyn Future<Output = Result<PathBuf, CoreError>> + Send + 'a>> {
        let payload = self.payload.clone();
        let delay = self.delay;
        Box::pin(async move {
            let safe_name = sanitize_asset_file_name(&asset.name)?;
            tokio::fs::create_dir_all(dest_dir)
                .await
                .map_err(|err| CoreError::UpdateCheck(err.to_string()))?;

            let total = payload.len() as u64;
            on_progress(UpdateProgress {
                downloaded_bytes: total / 2,
                total_bytes: Some(total),
            });

            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(CoreError::UpdateCheck("update download cancelled".into()));
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(CoreError::UpdateCheck("update download cancelled".into()));
            }

            if let Some(ref expected) = asset.sha256 {
                let actual = format_sha256_hex(&Sha256::digest(&payload));
                if !actual.eq_ignore_ascii_case(expected.trim().trim_start_matches("sha256:")) {
                    return Err(CoreError::UpdateCheck(format!(
                        "installer SHA-256 mismatch: expected {expected}, got {actual}"
                    )));
                }
            }

            let out_path = dest_dir.join(safe_name);
            tokio::fs::write(&out_path, &payload)
                .await
                .map_err(|err| CoreError::UpdateCheck(err.to_string()))?;

            on_progress(UpdateProgress {
                downloaded_bytes: total,
                total_bytes: Some(total),
            });
            Ok(out_path)
        })
    }
}

/// Deterministic [`UpdateInstaller`] recording launched installer paths without executing binaries.
#[derive(Debug, Default)]
pub struct RecordingUpdateInstaller {
    launched: Mutex<Vec<PathBuf>>,
}

impl RecordingUpdateInstaller {
    /// Returns all installer paths passed to [`Self::launch_installer`].
    pub fn launched_paths(&self) -> Vec<PathBuf> {
        self.launched
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl UpdateInstaller for RecordingUpdateInstaller {
    fn launch_installer(&self, installer_path: &Path) -> Result<(), CoreError> {
        if !installer_path.is_file() {
            return Err(CoreError::UpdateCheck(format!(
                "installer does not exist: {}",
                installer_path.display()
            )));
        }
        self.launched
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(installer_path.to_path_buf());
        Ok(())
    }
}

/// Selects the best matching Windows NSIS setup `.exe` asset for `target_arch` (`x86_64` or `aarch64`)
/// and attaches any sibling `.sha256` / `SHA256SUMS.txt` checksum URL.
///
/// Only `.exe` assets qualify, so the portable `Verve-<version>-windows-<arch>-portable.zip`
/// published next to the installer is never selected.
pub fn select_windows_nsis_asset(
    assets: &[GitHubReleaseAsset],
    target_arch: &str,
) -> Option<UpdateAsset> {
    let arch_tokens: &[&str] = match target_arch.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => &["arm64", "aarch64"],
        _ => &["x64", "amd64", "x86_64"],
    };

    let mut best: Option<(u8, &GitHubReleaseAsset)> = None;
    for asset in assets {
        let lower = asset.name.to_ascii_lowercase();
        if !lower.ends_with(".exe") || asset.browser_download_url.trim().is_empty() {
            continue;
        }
        // Explicitly reject MSI/other formats if somehow suffixed, and keep NSIS setup preference.
        let is_setup =
            lower.contains("setup") || lower.contains("nsis") || lower.contains("installer");
        let is_win = lower.contains("win");
        let matches_arch = arch_tokens.iter().any(|tok| lower.contains(tok));
        let matches_other_arch = if arch_tokens[0] == "arm64" {
            ["x64", "amd64", "x86_64"]
                .iter()
                .any(|tok| lower.contains(tok))
        } else {
            ["arm64", "aarch64"].iter().any(|tok| lower.contains(tok))
        };
        if matches_other_arch {
            continue;
        }

        let score = match (is_win, matches_arch, is_setup) {
            (true, true, true) => 4,
            (false, true, true) => 3,
            (true, false, true) if arch_tokens[0] == "x64" => 2,
            (true, true, false) => 1,
            _ => 0,
        };
        if score == 0 {
            continue;
        }
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, asset));
        }
    }

    let (_, chosen) = best?;
    let sha256 = chosen.digest.as_deref().and_then(normalize_sha256_hex);

    let exact_sha_name = format!("{}.sha256", chosen.name).to_ascii_lowercase();
    let checksum_url = assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase() == exact_sha_name)
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower == "sha256sums.txt" || lower == "sha256sums"
            })
        })
        .map(|a| a.browser_download_url.clone());

    Some(UpdateAsset {
        name: chosen.name.clone(),
        download_url: chosen.browser_download_url.clone(),
        size_bytes: chosen.size,
        sha256,
        checksum_url,
    })
}

/// Parses a SHA-256 hex digest for `asset_name` from a `.sha256` or `SHA256SUMS.txt` manifest.
pub fn parse_sha256_manifest(manifest_text: &str, asset_name: &str) -> Option<String> {
    let target_lower = asset_name.trim().to_ascii_lowercase();
    let mut bare_candidate: Option<String> = None;
    let mut non_empty_lines = 0usize;

    for raw_line in manifest_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        non_empty_lines += 1;

        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let Some(hex) = normalize_sha256_hex(first) else {
            continue;
        };

        if let Some(rest_file) = parts.next() {
            let cleaned = rest_file
                .trim_start_matches('*')
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(rest_file)
                .to_ascii_lowercase();
            if cleaned == target_lower {
                return Some(hex);
            }
        } else {
            bare_candidate = Some(hex);
        }
    }

    if non_empty_lines == 1 {
        bare_candidate
    } else {
        None
    }
}

/// Returns `true` when semantic version `candidate` is strictly greater than `current`.
///
/// Follows SemVer 2.0.0 precedence (numeric pre-release identifiers compare numerically, so
/// `1.0.0-rc.10` is newer than `1.0.0-rc.9`); build metadata is ignored. A missing patch
/// component is treated as `0`. Unparsable versions never count as newer.
pub fn is_newer_semver(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand.cmp_precedence(&cur).is_gt(),
        _ => false,
    }
}

/// Strips a leading `v` or `V` and surrounding whitespace from a version string.
pub fn normalize_version_tag(raw: &str) -> &str {
    strip_v_prefix(raw)
}

fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn format_sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn validate_download_url(url: &str) -> Result<(), CoreError> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let is_https = lower.starts_with("https://");
    let is_loopback_http = lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]");
    if !is_https && !is_loopback_http {
        return Err(CoreError::UpdateCheck(format!(
            "refusing insecure update download URL `{trimmed}` (HTTPS required)"
        )));
    }
    Ok(())
}

fn sanitize_asset_file_name(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_control)
    {
        return Err(CoreError::UpdateCheck(format!(
            "unsafe release asset file name `{raw}`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn strip_v_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

fn parse_semver(raw: &str) -> Option<semver::Version> {
    let stripped = strip_v_prefix(raw);
    if let Ok(version) = semver::Version::parse(stripped) {
        return Some(version);
    }
    // Accept `major.minor` tags (optionally with pre-release/build suffixes) as `major.minor.0`.
    let split_at = stripped.find(['-', '+']).unwrap_or(stripped.len());
    let (core, suffix) = stripped.split_at(split_at);
    if core.matches('.').count() == 1 {
        semver::Version::parse(&format!("{core}.0{suffix}")).ok()
    } else {
        None
    }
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
        assert!(is_newer_semver("1.0.0-rc.9", "1.0.0-rc.10"));
        assert!(is_newer_semver("0.2", "0.2.1"));
        assert!(!is_newer_semver("0.2.0", "v0.2"));
        assert!(!is_newer_semver("0.2.0+build.1", "0.2.0+build.2"));
    }

    #[test]
    fn busy_update_stages_block_background_checks() {
        assert!(UpdateStage::Verifying.is_busy());
        assert!(UpdateStage::Installing.is_busy());
        assert!(
            UpdateStage::Downloading {
                downloaded_bytes: 1,
                total_bytes: None
            }
            .is_busy()
        );
        assert!(!UpdateStage::Available.is_busy());
        assert!(!UpdateStage::UpToDate.is_busy());
        assert!(!UpdateStage::Idle.is_busy());
    }

    #[test]
    fn never_selects_the_portable_zip() {
        let zip = |name: &str| GitHubReleaseAsset {
            name: name.into(),
            browser_download_url: format!("https://example.com/{name}"),
            size: Some(10_000_000),
            digest: None,
        };
        let only_zip = vec![zip("Verve-0.1.0-windows-x64-portable.zip")];
        assert!(select_windows_nsis_asset(&only_zip, "x86_64").is_none());

        let mixed = vec![
            zip("Verve-0.1.0-windows-x64-portable.zip"),
            zip("Verve-0.1.0-windows-x64-portable.zip.sha256"),
            zip("Verve-0.1.0-windows-x64-setup.exe"),
        ];
        let chosen = select_windows_nsis_asset(&mixed, "x86_64").expect("installer asset");
        assert_eq!(chosen.name, "Verve-0.1.0-windows-x64-setup.exe");
    }

    #[test]
    fn selects_windows_nsis_asset_for_x64_and_arm64_with_checksum() {
        let digest = "a".repeat(64);
        let assets = vec![
            GitHubReleaseAsset {
                name: "Verve-0.1.0-windows-x64-setup.exe".into(),
                browser_download_url: "https://example.com/Verve-0.1.0-windows-x64-setup.exe"
                    .into(),
                size: Some(12_345_678),
                digest: Some(format!("sha256:{digest}")),
            },
            GitHubReleaseAsset {
                name: "Verve-0.1.0-windows-x64-setup.exe.sha256".into(),
                browser_download_url:
                    "https://example.com/Verve-0.1.0-windows-x64-setup.exe.sha256".into(),
                size: Some(100),
                digest: None,
            },
            GitHubReleaseAsset {
                name: "Verve-0.1.0-windows-arm64-setup.exe".into(),
                browser_download_url: "https://example.com/Verve-0.1.0-windows-arm64-setup.exe"
                    .into(),
                size: Some(11_000_000),
                digest: None,
            },
            GitHubReleaseAsset {
                name: "SHA256SUMS.txt".into(),
                browser_download_url: "https://example.com/SHA256SUMS.txt".into(),
                size: Some(200),
                digest: None,
            },
        ];

        let x64 = select_windows_nsis_asset(&assets, "x86_64").expect("x64 asset");
        assert_eq!(x64.name, "Verve-0.1.0-windows-x64-setup.exe");
        assert_eq!(x64.sha256.as_deref(), Some(digest.as_str()));
        assert_eq!(
            x64.checksum_url.as_deref(),
            Some("https://example.com/Verve-0.1.0-windows-x64-setup.exe.sha256")
        );

        let arm64 = select_windows_nsis_asset(&assets, "aarch64").expect("arm64 asset");
        assert_eq!(arm64.name, "Verve-0.1.0-windows-arm64-setup.exe");
        assert_eq!(arm64.sha256, None);
        assert_eq!(
            arm64.checksum_url.as_deref(),
            Some("https://example.com/SHA256SUMS.txt")
        );
    }

    #[test]
    fn parses_sha256_manifest_formats() {
        let hex_a = "0123456789abcdef".repeat(4);
        let hex_b = "fedcba9876543210".repeat(4);
        let sums = format!(
            "# Verve checksums\n{hex_a}  Verve-0.1.0-windows-x64-setup.exe\n{hex_b} *dist/Verve-0.1.0-windows-arm64-setup.exe\n"
        );
        assert_eq!(
            parse_sha256_manifest(&sums, "Verve-0.1.0-windows-x64-setup.exe").as_deref(),
            Some(hex_a.as_str())
        );
        assert_eq!(
            parse_sha256_manifest(&sums, "Verve-0.1.0-windows-arm64-setup.exe").as_deref(),
            Some(hex_b.as_str())
        );
        assert_eq!(
            parse_sha256_manifest(&format!("{hex_a}\n"), "anything.exe").as_deref(),
            Some(hex_a.as_str())
        );
        assert_eq!(parse_sha256_manifest(&sums, "missing.exe"), None);
    }

    #[tokio::test]
    async fn reqwest_downloader_refuses_assets_without_checksum() {
        let dir = tempfile::tempdir().expect("tempdir");
        let asset = UpdateAsset {
            name: "Verve-9.9.9-windows-x64-setup.exe".into(),
            download_url: "https://example.invalid/Verve-9.9.9-windows-x64-setup.exe".into(),
            size_bytes: None,
            sha256: None,
            checksum_url: None,
        };
        let err = ReqwestUpdateDownloader
            .download_installer(
                &asset,
                dir.path(),
                CancellationToken::new(),
                Arc::new(|_| {}),
            )
            .await
            .expect_err("unverifiable installer must be refused");
        assert!(
            err.to_string()
                .contains("no SHA-256 digest or checksum file"),
            "unexpected error: {err}"
        );
        assert!(
            std::fs::read_dir(dir.path())
                .expect("read dest dir")
                .next()
                .is_none(),
            "no installer bytes may be written"
        );
    }
}
