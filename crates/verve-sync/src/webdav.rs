//! RFC 4918 WebDAV [`BackupBackend`] built over `reqwest` and `quick-xml`.
//!
//! Compatible with Nextcloud, OwnCloud, Jianguoyun, Alist, nginx/Apache `mod_dav`, and
//! any standard WebDAV server supporting HTTP Basic Auth, `MKCOL`, `PROPFIND`, `PUT`, `GET`,
//! and `DELETE`.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use quick_xml::NsReader;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use reqwest::{Client, Method, StatusCode};

use crate::{BackupBackend, BackupMeta, SyncError, validate_snapshot_id};

const ARCHIVE_EXT: &str = ".verve-backup";
const META_EXT: &str = ".meta.json";

/// Default per-request HTTP timeout for WebDAV metadata requests (`PROPFIND`, `MKCOL`, `DELETE`).
pub const DEFAULT_WEBDAV_TIMEOUT: Duration = Duration::from_secs(30);

/// Default per-request HTTP timeout for large WebDAV archive uploads and downloads (`PUT`, `GET`).
pub const DEFAULT_WEBDAV_TRANSFER_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum number of retries on transient WebDAV status codes (`423`, `429`, `503`).
const MAX_TRANSIENT_RETRIES: usize = 3;

/// Maximum backoff wait for a single retry (even if `Retry-After` requests longer).
const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Maximum response body size accepted for WebDAV `PROPFIND` XML listings (`8 MiB`).
pub const MAX_PROPFIND_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum response body size accepted when downloading a WebDAV backup archive (`64 MiB`).
pub const MAX_ARCHIVE_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum response body size accepted when fetching a sidecar `.meta.json` file (`1 MiB`).
const MAX_META_RESPONSE_BYTES: u64 = 1024 * 1024;

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:getcontentlength/>
    <d:getlastmodified/>
    <d:resourcetype/>
  </d:prop>
</d:propfind>"#;

/// Connection parameters for [`WebDavBackend`].
#[derive(Clone, PartialEq, Eq)]
pub struct WebDavEndpoint {
    /// Base WebDAV URL (for example `https://dav.example.com/remote.php/dav/files/alice`).
    pub url: String,
    /// Optional HTTP Basic Auth username.
    pub username: String,
    /// Optional HTTP Basic Auth password or app token.
    pub password: String,
    /// Relative collection directory inside `url` storing Verve backup snapshots.
    pub remote_dir: String,
    /// Per-request HTTP timeout for metadata operations (`PROPFIND`, `MKCOL`, `DELETE`, `.meta.json`).
    pub timeout: Duration,
    /// Per-request HTTP timeout for archive transfers (`PUT`, `GET` of `.verve-backup`).
    pub transfer_timeout: Duration,
    /// Optional proxy URL (for example `http://127.0.0.1:7897`) used when WebDAV proxy routing is enabled.
    pub proxy_url: Option<String>,
}

impl fmt::Debug for WebDavEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scrubbed_url = scrub_webdav_url(&self.url);
        let redacted_username = if self.username.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        let redacted_password = if self.password.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        let scrubbed_proxy = self.proxy_url.as_deref().map(scrub_webdav_url);
        f.debug_struct("WebDavEndpoint")
            .field("url", &scrubbed_url)
            .field("username", &redacted_username)
            .field("password", &redacted_password)
            .field("remote_dir", &self.remote_dir)
            .field("timeout", &self.timeout)
            .field("transfer_timeout", &self.transfer_timeout)
            .field("proxy_url", &scrubbed_proxy)
            .finish()
    }
}

impl WebDavEndpoint {
    /// Creates a [`WebDavEndpoint`] with default 30-second metadata timeout and 120-second
    /// archive transfer timeout.
    pub fn new(
        url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        remote_dir: impl Into<String>,
    ) -> Self {
        Self {
            url: url.into(),
            username: username.into(),
            password: password.into(),
            remote_dir: remote_dir.into(),
            timeout: DEFAULT_WEBDAV_TIMEOUT,
            transfer_timeout: DEFAULT_WEBDAV_TRANSFER_TIMEOUT,
            proxy_url: None,
        }
    }

    /// Configures a custom timeout for large archive uploads and downloads.
    pub fn with_transfer_timeout(mut self, transfer_timeout: Duration) -> Self {
        self.transfer_timeout = transfer_timeout;
        self
    }

    /// Configures an optional HTTP/SOCKS proxy URL for WebDAV requests.
    pub fn with_proxy_url(mut self, proxy_url: Option<String>) -> Self {
        self.proxy_url = proxy_url.and_then(|u| {
            let trimmed = u.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        self
    }
}

/// Asynchronous real-IP DNS lookup callback `(host, want_ipv6) -> Vec<IpAddr>` used by
/// [`WebDavDirectBypass`] to resolve hostnames outside TUN Fake-IP interception.
pub type WebDavDnsLookup =
    Arc<dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Vec<IpAddr>> + Send>> + Send + Sync>;

/// Physical-interface + real-IP DNS bypass applied to direct WebDAV connections while TUN is active.
#[derive(Clone)]
pub struct WebDavDirectBypass {
    /// Physical non-TUN local IP address to bind direct outbound WebDAV sockets to.
    pub local_addr: IpAddr,
    /// Optional real-IP DNS lookup callback (typically backed by `ProxyKernel::query_dns`).
    pub dns_lookup: Option<WebDavDnsLookup>,
}

impl fmt::Debug for WebDavDirectBypass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebDavDirectBypass")
            .field("local_addr", &self.local_addr)
            .field("has_dns_lookup", &self.dns_lookup.is_some())
            .finish()
    }
}

/// WebDAV backup backend implementing [`BackupBackend`].
#[derive(Clone)]
pub struct WebDavBackend {
    client: Client,
    base_url: String,
    base_query: Option<String>,
    remote_segments: Vec<String>,
    username: String,
    password: String,
    metadata_timeout: Duration,
    transfer_timeout: Duration,
    max_propfind_bytes: u64,
    max_archive_bytes: u64,
}

impl fmt::Debug for WebDavBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scrubbed_base_url = scrub_webdav_url(&self.base_url);
        let redacted_username = if self.username.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        let redacted_password = if self.password.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        f.debug_struct("WebDavBackend")
            .field("base_url", &scrubbed_base_url)
            .field("remote_segments", &self.remote_segments)
            .field("username", &redacted_username)
            .field("password", &redacted_password)
            .field("metadata_timeout", &self.metadata_timeout)
            .field("transfer_timeout", &self.transfer_timeout)
            .field("max_propfind_bytes", &self.max_propfind_bytes)
            .field("max_archive_bytes", &self.max_archive_bytes)
            .finish()
    }
}

impl WebDavBackend {
    /// Validates `endpoint` and constructs a ready-to-use [`WebDavBackend`].
    pub fn new(endpoint: WebDavEndpoint) -> Result<Self, SyncError> {
        Self::new_with_direct_bypass(endpoint, None)
    }

    /// Validates `endpoint` and constructs a [`WebDavBackend`], optionally binding direct
    /// (non-proxied) connections to a physical non-TUN interface IP + real-IP DNS resolver while
    /// TUN is active.
    pub fn new_with_direct_bypass(
        endpoint: WebDavEndpoint,
        direct_bypass: Option<WebDavDirectBypass>,
    ) -> Result<Self, SyncError> {
        let raw_trimmed = endpoint.url.trim();
        if !(raw_trimmed.starts_with("http://") || raw_trimmed.starts_with("https://")) {
            return Err(SyncError::InvalidConfig(
                "WebDAV URL must start with http:// or https://".into(),
            ));
        }

        // Preserve any query string from `base_url` while trimming trailing slashes from the path.
        let without_fragment = raw_trimmed.split('#').next().unwrap_or(raw_trimmed);
        let (path_part, base_query) = match without_fragment.split_once('?') {
            Some((before, q)) if !q.is_empty() => (before, Some(q.to_owned())),
            Some((before, _)) => (before, None),
            None => (without_fragment, None),
        };
        let base_url = path_part.trim_end_matches('/').to_owned();

        let remote_segments = normalize_remote_segments(&endpoint.remote_dir)?;
        let metadata_timeout = if endpoint.timeout.is_zero() {
            DEFAULT_WEBDAV_TIMEOUT
        } else {
            endpoint.timeout
        };
        let transfer_timeout = if endpoint.transfer_timeout.is_zero() {
            DEFAULT_WEBDAV_TRANSFER_TIMEOUT
        } else {
            endpoint.transfer_timeout
        };

        let mut builder =
            Client::builder().user_agent(format!("verve/{}", env!("CARGO_PKG_VERSION")));
        let explicit_proxy = endpoint
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(trimmed) = explicit_proxy {
            let proxy = reqwest::Proxy::all(trimmed).map_err(|err| {
                SyncError::InvalidConfig(format!("invalid WebDAV proxy URL: {err}"))
            })?;
            builder = builder.no_proxy().proxy(proxy);
        } else {
            builder = builder.no_proxy();
            if let Some(bypass) =
                direct_bypass.filter(|b| should_apply_direct_local_addr(&base_url, b.local_addr))
            {
                builder = builder
                    .local_address(bypass.local_addr)
                    .dns_resolver(Arc::new(WebDavDirectResolver {
                        want_ipv6: bypass.local_addr.is_ipv6(),
                        dns_lookup: bypass.dns_lookup,
                    }));
            }
        }
        let client = builder.build().map_err(|err| {
            SyncError::Backend(format!("failed to build WebDAV HTTP client: {err}"))
        })?;

        Ok(Self {
            client,
            base_url,
            base_query,
            remote_segments,
            username: endpoint.username.trim().to_owned(),
            password: endpoint.password,
            metadata_timeout,
            transfer_timeout,
            max_propfind_bytes: MAX_PROPFIND_RESPONSE_BYTES,
            max_archive_bytes: MAX_ARCHIVE_DOWNLOAD_BYTES,
        })
    }

    #[cfg(test)]
    fn with_response_limits(mut self, max_propfind_bytes: u64, max_archive_bytes: u64) -> Self {
        self.max_propfind_bytes = max_propfind_bytes;
        self.max_archive_bytes = max_archive_bytes;
        self
    }

    fn append_query(&self, mut url: String) -> String {
        if let Some(ref q) = self.base_query {
            url.push('?');
            url.push_str(q);
        }
        url
    }

    fn root_probe_url(&self) -> String {
        self.append_query(format!("{}/", self.base_url))
    }

    fn segment_url(&self, count: usize) -> String {
        let mut url = self.base_url.clone();
        for segment in self.remote_segments.iter().take(count) {
            url.push('/');
            url.push_str(&encode_segment(segment));
        }
        self.append_query(url)
    }

    fn collection_url(&self) -> String {
        let mut url = self.base_url.clone();
        for segment in &self.remote_segments {
            url.push('/');
            url.push_str(&encode_segment(segment));
        }
        url.push('/');
        self.append_query(url)
    }

    fn collection_path_segments(&self) -> Vec<String> {
        let raw_url = self.collection_url();
        extract_decoded_path_segments(&raw_url)
    }

    fn file_url(&self, file_name: &str) -> String {
        let mut url = self.base_url.clone();
        for segment in &self.remote_segments {
            url.push('/');
            url.push_str(&encode_segment(segment));
        }
        url.push('/');
        url.push_str(&encode_segment(file_name));
        self.append_query(url)
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    /// Executes a request with bounded retry backoff on transient WebDAV status codes
    /// (`423 Locked`, `429 Too Many Requests`, `503 Service Unavailable`).
    async fn send_with_retry<F>(
        &self,
        action: &str,
        url: &str,
        mut build_req: F,
    ) -> Result<reqwest::Response, SyncError>
    where
        F: FnMut() -> reqwest::RequestBuilder,
    {
        for attempt in 0..=MAX_TRANSIENT_RETRIES {
            let resp = self.apply_auth(build_req()).send().await.map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV {action} `{}` failed: {}",
                    scrub_webdav_url(url),
                    format_reqwest_error(err)
                ))
            })?;

            let status = resp.status();
            let retryable = matches!(status.as_u16(), 423 | 429 | 503);
            if retryable && attempt < MAX_TRANSIENT_RETRIES {
                let delay = retry_delay_from_response(&resp, attempt);
                tokio::time::sleep(delay).await;
                continue;
            }
            return Ok(resp);
        }
        unreachable!("retry loop always returns on final attempt")
    }

    async fn propfind_depth_zero(&self, url: &str) -> Result<StatusCode, SyncError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method");
        let resp = self
            .send_with_retry("PROPFIND", url, || {
                self.client
                    .request(propfind.clone(), url)
                    .timeout(self.metadata_timeout)
                    .header("Depth", "0")
                    .header("Content-Type", "application/xml; charset=utf-8")
                    .body(PROPFIND_BODY)
            })
            .await?;
        Ok(resp.status())
    }

    /// Verifies server reachability and credentials using a `PROPFIND Depth: 0` probe.
    pub async fn test_connection(&self) -> Result<(), SyncError> {
        let probe_url = self.root_probe_url();
        let status = self.propfind_depth_zero(&probe_url).await?;
        if status.is_success() || status == StatusCode::MULTI_STATUS {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(webdav_status_error("PROPFIND", &probe_url, status));
        }
        if status == StatusCode::INSUFFICIENT_STORAGE {
            return Err(webdav_status_error("PROPFIND", &probe_url, status));
        }

        // Fallback to OPTIONS for minimal servers that reject PROPFIND on root.
        let options_resp = self
            .send_with_retry("OPTIONS", &probe_url, || {
                self.client
                    .request(Method::OPTIONS, &probe_url)
                    .timeout(self.metadata_timeout)
            })
            .await?;
        let opt_status = options_resp.status();
        if opt_status.is_success() {
            Ok(())
        } else {
            Err(SyncError::Backend(format!(
                "WebDAV server returned HTTP {} (PROPFIND) / {} (OPTIONS)",
                status.as_u16(),
                opt_status.as_u16()
            )))
        }
    }

    /// Ensures the configured remote backup directory hierarchy exists.
    ///
    /// Probes with `PROPFIND Depth: 0` first to avoid spurious `403`/`409` `MKCOL` rejections
    /// on providers like Jianguoyun when the collection already exists.
    pub async fn ensure_remote_dir(&self) -> Result<(), SyncError> {
        if self.remote_segments.is_empty() {
            return Ok(());
        }

        // Fast path: check if the full target collection already exists.
        let final_url = self.collection_url();
        if let Ok(status) = self.propfind_depth_zero(&final_url).await
            && (status.is_success() || status == StatusCode::MULTI_STATUS)
        {
            return Ok(());
        }

        let mkcol = Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP method");
        for idx in 1..=self.remote_segments.len() {
            let current = self.segment_url(idx);
            let probe_url = self.append_query(format!(
                "{}/",
                current
                    .split('?')
                    .next()
                    .unwrap_or(&current)
                    .trim_end_matches('/')
            ));
            if let Ok(probe_status) = self.propfind_depth_zero(&probe_url).await
                && (probe_status.is_success() || probe_status == StatusCode::MULTI_STATUS)
            {
                continue;
            }

            let resp = self
                .send_with_retry("MKCOL", &current, || {
                    self.client
                        .request(mkcol.clone(), &current)
                        .timeout(self.metadata_timeout)
                })
                .await?;

            let status = resp.status();
            // 201 Created, 200 OK, 405 Method Not Allowed (already exists), 301/302 redirect.
            if status.is_success()
                || status == StatusCode::METHOD_NOT_ALLOWED
                || status.is_redirection()
            {
                continue;
            }
            // Jianguoyun returns 403 on existing directories and some servers return 409 on races;
            // re-verify existence via PROPFIND Depth: 0 before failing.
            if (status == StatusCode::FORBIDDEN || status == StatusCode::CONFLICT)
                && let Ok(reprobe) = self.propfind_depth_zero(&probe_url).await
                && (reprobe.is_success() || reprobe == StatusCode::MULTI_STATUS)
            {
                continue;
            }
            return Err(webdav_status_error("MKCOL", &current, status));
        }
        Ok(())
    }

    async fn fetch_meta_file(&self, file_name: &str) -> Result<Option<BackupMeta>, bool> {
        let url = self.file_url(file_name);
        let Ok(resp) = self
            .send_with_retry("GET", &url, || {
                self.client.get(&url).timeout(self.metadata_timeout)
            })
            .await
        else {
            return Ok(None);
        };
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(true);
        }
        if !resp.status().is_success() {
            return Ok(None);
        }
        let Ok(bytes) = read_response_bytes_bounded(
            resp,
            MAX_META_RESPONSE_BYTES,
            "WebDAV snapshot metadata response",
        )
        .await
        else {
            return Ok(None);
        };
        Ok(serde_json::from_slice::<BackupMeta>(&bytes).ok())
    }
}

impl BackupBackend for WebDavBackend {
    async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method");
        let url = self.collection_url();
        let resp = self
            .send_with_retry("PROPFIND", &url, || {
                self.client
                    .request(propfind.clone(), &url)
                    .timeout(self.metadata_timeout)
                    .header("Depth", "1")
                    .header("Content-Type", "application/xml; charset=utf-8")
                    .body(PROPFIND_BODY)
            })
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !(status.is_success() || status == StatusCode::MULTI_STATUS) {
            return Err(webdav_status_error("PROPFIND", &url, status));
        }

        let body = read_response_text_bounded(
            resp,
            self.max_propfind_bytes,
            "WebDAV PROPFIND response body",
        )
        .await?;
        let collection_segments = self.collection_path_segments();
        let entries = parse_propfind_entries(&body, Some(&collection_segments))?;

        let mut archives: BTreeMap<String, Option<u64>> = BTreeMap::new();
        let mut meta_files: BTreeMap<String, String> = BTreeMap::new();

        for entry in entries {
            if let Some(id) = entry.file_name.strip_suffix(ARCHIVE_EXT)
                && validate_snapshot_id(id).is_ok()
            {
                archives.insert(id.to_owned(), entry.content_length);
            } else if let Some(id) = entry.file_name.strip_suffix(META_EXT)
                && validate_snapshot_id(id).is_ok()
            {
                meta_files.insert(id.to_owned(), entry.file_name);
            }
        }

        let mut snapshots = Vec::with_capacity(archives.len());
        let mut rate_limited = false;
        for (id, content_length) in archives {
            let meta = if !rate_limited && let Some(meta_file_name) = meta_files.get(&id) {
                match self.fetch_meta_file(meta_file_name).await {
                    Ok(parsed) => parsed,
                    Err(true) => {
                        // Server is rate-limiting: fall back to PROPFIND metadata for the rest.
                        rate_limited = true;
                        None
                    }
                    Err(false) => None,
                }
            } else {
                None
            };

            let meta = meta.unwrap_or_else(|| BackupMeta {
                id: id.clone(),
                created_at_unix_secs: parse_timestamp_from_snapshot_id(&id).unwrap_or(0),
                size_bytes: content_length.unwrap_or(0),
                checksum_sha256: String::new(),
            });
            snapshots.push(meta);
        }

        snapshots.sort_by(|a, b| {
            b.created_at_unix_secs
                .cmp(&a.created_at_unix_secs)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(snapshots)
    }

    async fn push_snapshot(&self, archive: &[u8], meta: &BackupMeta) -> Result<(), SyncError> {
        validate_snapshot_id(&meta.id)?;
        self.ensure_remote_dir().await?;

        let archive_url = self.file_url(&format!("{}{ARCHIVE_EXT}", meta.id));
        let put_archive = self
            .send_with_retry("PUT", &archive_url, || {
                self.client
                    .put(&archive_url)
                    .timeout(self.transfer_timeout)
                    .header("Content-Type", "application/octet-stream")
                    .body(archive.to_vec())
            })
            .await?;

        if !put_archive.status().is_success() {
            return Err(webdav_status_error(
                "PUT",
                &archive_url,
                put_archive.status(),
            ));
        }

        let meta_json = serde_json::to_vec_pretty(meta).map_err(|err| {
            SyncError::Backend(format!("failed to serialize snapshot metadata: {err}"))
        })?;
        let meta_url = self.file_url(&format!("{}{META_EXT}", meta.id));
        let put_meta_res = self
            .send_with_retry("PUT", &meta_url, || {
                self.client
                    .put(&meta_url)
                    .timeout(self.metadata_timeout)
                    .header("Content-Type", "application/json")
                    .body(meta_json.clone())
            })
            .await;

        let meta_err = match put_meta_res {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => webdav_status_error("PUT", &meta_url, resp.status()),
            Err(err) => err,
        };

        // Clean up the uploaded `.verve-backup` on partial failure so no orphan remains.
        let _ = self
            .apply_auth(
                self.client
                    .delete(&archive_url)
                    .timeout(self.metadata_timeout),
            )
            .send()
            .await;
        Err(meta_err)
    }

    async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
        validate_snapshot_id(id)?;
        let archive_url = self.file_url(&format!("{id}{ARCHIVE_EXT}"));
        let resp = self
            .send_with_retry("GET", &archive_url, || {
                self.client.get(&archive_url).timeout(self.transfer_timeout)
            })
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(SyncError::NotFound(id.to_owned()));
        }
        if !status.is_success() {
            return Err(webdav_status_error("GET", &archive_url, status));
        }

        read_response_bytes_bounded(resp, self.max_archive_bytes, "WebDAV snapshot archive body")
            .await
    }

    async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
        validate_snapshot_id(id)?;
        let archive_url = self.file_url(&format!("{id}{ARCHIVE_EXT}"));
        let resp = self
            .send_with_retry("DELETE", &archive_url, || {
                self.client
                    .delete(&archive_url)
                    .timeout(self.metadata_timeout)
            })
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(SyncError::NotFound(id.to_owned()));
        }
        if !status.is_success() {
            return Err(webdav_status_error("DELETE", &archive_url, status));
        }

        // Best-effort removal of sidecar metadata file.
        let meta_url = self.file_url(&format!("{id}{META_EXT}"));
        let _ = self
            .apply_auth(self.client.delete(&meta_url).timeout(self.metadata_timeout))
            .send()
            .await;

        Ok(())
    }
}

fn webdav_status_error(action: &str, url: &str, status: StatusCode) -> SyncError {
    let scrubbed = scrub_webdav_url(url);
    match status {
        StatusCode::INSUFFICIENT_STORAGE => SyncError::InsufficientStorage(format!(
            "WebDAV {action} `{scrubbed}` failed: server storage quota exceeded (HTTP 507)"
        )),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => SyncError::Backend(format!(
            "WebDAV {action} `{scrubbed}` authentication failed (HTTP {})",
            status.as_u16()
        )),
        _ => SyncError::Backend(format!(
            "WebDAV {action} `{scrubbed}` returned HTTP {}",
            status.as_u16()
        )),
    }
}

fn retry_delay_from_response(resp: &reqwest::Response, attempt: usize) -> Duration {
    if let Some(secs) = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs).min(MAX_RETRY_DELAY);
    }
    let backoff_ms = 150u64.saturating_mul(1u64 << attempt.min(4));
    Duration::from_millis(backoff_ms).min(MAX_RETRY_DELAY)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PropfindEntry {
    file_name: String,
    content_length: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTextTag {
    Href,
    ContentLength,
    Status,
}

fn is_dav_namespace(ns: ResolveResult<'_>) -> bool {
    match ns {
        ResolveResult::Bound(namespace) => namespace.as_ref().eq_ignore_ascii_case("DAV:"),
        ResolveResult::Unbound => true,
        ResolveResult::Unknown(_) => false,
    }
}

fn http_status_is_2xx(raw_status: &str) -> bool {
    let mut parts = raw_status.split_whitespace();
    let _http_ver = parts.next();
    let Some(code_str) = parts.next() else {
        return false;
    };
    matches!(code_str.parse::<u16>(), Ok(200..=299))
}

fn parse_propfind_entries(
    xml: &str,
    collection_segments: Option<&[String]>,
) -> Result<Vec<PropfindEntry>, SyncError> {
    let mut reader = NsReader::from_str(xml);
    // Do NOT trim per-chunk text so spaces around entity references (`a &amp; b`) are preserved.
    reader.config_mut().trim_text(false);

    let mut entries = Vec::new();
    let mut in_response = false;
    let mut in_propstat = false;
    let mut response_depth: usize = 0;

    let mut active_tag: Option<ActiveTextTag> = None;
    let mut text_buf = String::new();

    let mut current_href: Option<String> = None;
    let mut response_length: Option<u64> = None;
    let mut response_is_collection = false;

    let mut propstat_status: Option<String> = None;
    let mut propstat_length: Option<u64> = None;
    let mut propstat_is_collection = false;

    let mut buf = Vec::new();
    loop {
        match reader.read_resolved_event_into(&mut buf) {
            Ok((ns, Event::Start(ref ev))) => {
                let is_dav = is_dav_namespace(ns);
                let local = ev.local_name().as_ref().to_ascii_lowercase();
                if in_response {
                    response_depth += 1;
                }
                if is_dav {
                    match local.as_str() {
                        "response" if !in_response => {
                            in_response = true;
                            response_depth = 1;
                            current_href = None;
                            response_length = None;
                            response_is_collection = false;
                            in_propstat = false;
                            active_tag = None;
                            text_buf.clear();
                        }
                        "propstat" if in_response && !in_propstat => {
                            in_propstat = true;
                            propstat_status = None;
                            propstat_length = None;
                            propstat_is_collection = false;
                        }
                        "collection" if in_propstat => {
                            propstat_is_collection = true;
                        }
                        "href" if in_response && response_depth == 2 && !in_propstat => {
                            active_tag = Some(ActiveTextTag::Href);
                            text_buf.clear();
                        }
                        "getcontentlength" if in_propstat => {
                            active_tag = Some(ActiveTextTag::ContentLength);
                            text_buf.clear();
                        }
                        "status" if in_propstat => {
                            active_tag = Some(ActiveTextTag::Status);
                            text_buf.clear();
                        }
                        _ => {}
                    }
                }
            }
            Ok((ns, Event::Empty(ref ev))) => {
                if in_propstat && is_dav_namespace(ns) {
                    let local = ev.local_name().as_ref().to_ascii_lowercase();
                    if local == "collection" {
                        propstat_is_collection = true;
                    }
                }
            }
            Ok((_, Event::Text(ref ev))) => {
                if active_tag.is_some() {
                    text_buf.push_str(&ev.xml10_content());
                }
            }
            Ok((_, Event::CData(ref ev))) => {
                if active_tag.is_some() {
                    text_buf.push_str(ev.as_ref());
                }
            }
            Ok((_, Event::GeneralRef(ref ev))) => {
                if active_tag.is_some() {
                    let raw_entity: &str = ev.as_ref();
                    match raw_entity {
                        "amp" => text_buf.push('&'),
                        "lt" => text_buf.push('<'),
                        "gt" => text_buf.push('>'),
                        "quot" => text_buf.push('"'),
                        "apos" => text_buf.push('\''),
                        _ => {
                            if let Ok(Some(ch)) = ev.resolve_char_ref() {
                                text_buf.push(ch);
                            }
                        }
                    }
                }
            }
            Ok((ns, Event::End(ref ev))) => {
                let is_dav = is_dav_namespace(ns);
                let local = ev.local_name().as_ref().to_ascii_lowercase();
                if is_dav {
                    match local.as_str() {
                        "href" if active_tag == Some(ActiveTextTag::Href) => {
                            current_href = Some(text_buf.trim().to_owned());
                            active_tag = None;
                            text_buf.clear();
                        }
                        "getcontentlength" if active_tag == Some(ActiveTextTag::ContentLength) => {
                            propstat_length = text_buf.trim().parse::<u64>().ok();
                            active_tag = None;
                            text_buf.clear();
                        }
                        "status" if active_tag == Some(ActiveTextTag::Status) => {
                            propstat_status = Some(text_buf.trim().to_owned());
                            active_tag = None;
                            text_buf.clear();
                        }
                        "propstat" if in_propstat => {
                            let status_ok =
                                propstat_status.as_deref().is_none_or(http_status_is_2xx);
                            if status_ok {
                                if propstat_is_collection {
                                    response_is_collection = true;
                                }
                                if propstat_length.is_some() {
                                    response_length = propstat_length;
                                }
                            }
                            in_propstat = false;
                            active_tag = None;
                            text_buf.clear();
                        }
                        "response" if in_response && response_depth == 1 => {
                            if !response_is_collection
                                && let Some(href) = current_href.take()
                                && let Some(file_name) =
                                    extract_direct_child_file_name(&href, collection_segments)
                            {
                                entries.push(PropfindEntry {
                                    file_name,
                                    content_length: response_length,
                                });
                            }
                            in_response = false;
                            in_propstat = false;
                            active_tag = None;
                            text_buf.clear();
                        }
                        _ => {}
                    }
                }
                if in_response {
                    response_depth = response_depth.saturating_sub(1);
                }
            }
            Ok((_, Event::Eof)) => break,
            Err(err) => {
                return Err(SyncError::Backend(format!(
                    "failed to parse WebDAV PROPFIND XML: {err}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }

    Ok(entries)
}

fn extract_decoded_path_segments(raw_url_or_path: &str) -> Vec<String> {
    let trimmed = raw_url_or_path.trim();
    let path_only = if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        parsed.path().to_owned()
    } else {
        trimmed
            .split(['?', '#'])
            .next()
            .unwrap_or(trimmed)
            .to_owned()
    };
    path_only
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(|seg| percent_decode_str(seg).decode_utf8_lossy().into_owned())
        .collect()
}

fn extract_direct_child_file_name(
    href: &str,
    collection_segments: Option<&[String]>,
) -> Option<String> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if without_query.ends_with('/') {
        return None;
    }

    let href_segments = extract_decoded_path_segments(trimmed);
    let file_name = href_segments.last()?.clone();
    if file_name.is_empty() {
        return None;
    }

    if let Some(col) = collection_segments
        && !col.is_empty()
    {
        // Exact prefix match: href must be a direct child (exactly one segment deeper).
        if href_segments.starts_with(col) {
            if href_segments.len() != col.len() + 1 {
                return None;
            }
            return Some(file_name);
        }
        // Self entry (even under a rewritten reverse-proxy prefix).
        if href_segments.ends_with(col) {
            return None;
        }
        // Sub-path match (e.g. proxy added/stripped leading prefix before `col`):
        // if `col` appears as a contiguous slice inside `href_segments`, ensure the file
        // is immediately after `col` (not in a nested subdirectory).
        if let Some(pos) = href_segments
            .windows(col.len())
            .rposition(|window| window == col)
        {
            if pos + col.len() + 1 != href_segments.len() {
                return None;
            }
            return Some(file_name);
        }
    }

    Some(file_name)
}

fn normalize_remote_segments(raw: &str) -> Result<Vec<String>, SyncError> {
    let mut segments = Vec::new();
    for segment in raw.split(['/', '\\']) {
        let trimmed = segment.trim();
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        if trimmed == ".." {
            return Err(SyncError::InvalidConfig(
                "WebDAV remote directory must not contain `..`".into(),
            ));
        }
        segments.push(trimmed.to_owned());
    }
    Ok(segments)
}

fn encode_segment(segment: &str) -> String {
    utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string()
}

fn scrub_webdav_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = reqwest::Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        return parsed.into();
    }

    // Fallback for malformed URL strings: strip fragment, query, and authority userinfo.
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let Some(scheme_idx) = without_query.find("://") else {
        return without_query.to_owned();
    };
    let scheme_and_sep = &without_query[..scheme_idx + 3];
    let rest = &without_query[scheme_idx + 3..];
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host_port = match authority.rfind('@') {
        Some(at_idx) => &authority[at_idx + 1..],
        None => authority,
    };
    format!("{scheme_and_sep}{host_port}{path}")
}

struct WebDavDirectResolver {
    want_ipv6: bool,
    dns_lookup: Option<WebDavDnsLookup>,
}

impl reqwest::dns::Resolve for WebDavDirectResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        let want_ipv6 = self.want_ipv6;
        let dns_lookup = self.dns_lookup.clone();
        Box::pin(async move {
            if let Some(lookup) = dns_lookup {
                let resolved: Vec<SocketAddr> = lookup(host.clone(), want_ipv6)
                    .await
                    .into_iter()
                    .filter(|ip| is_usable_direct_ip(*ip, want_ipv6))
                    .map(|ip| SocketAddr::new(ip, 0))
                    .collect();
                if !resolved.is_empty() {
                    let addrs: reqwest::dns::Addrs = Box::new(resolved.into_iter());
                    return Ok(addrs);
                }
            }

            let system_addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| is_usable_direct_ip(addr.ip(), want_ipv6))
                .collect();
            if !system_addrs.is_empty() {
                let addrs: reqwest::dns::Addrs = Box::new(system_addrs.into_iter());
                return Ok(addrs);
            }

            Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                format!(
                    "no real {} address resolved for `{host}` while bypassing TUN",
                    if want_ipv6 { "IPv6" } else { "IPv4" }
                ),
            )) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

fn is_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0)
                || (s[0] == 0xfc00 && (s[1] & 0xc000) == 0)
        }
    }
}

fn is_usable_direct_ip(ip: IpAddr, want_ipv6: bool) -> bool {
    ip.is_ipv6() == want_ipv6 && !ip.is_unspecified() && !is_fake_ip(ip)
}

fn should_apply_direct_local_addr(url: &str, local_addr: IpAddr) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return false;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip.is_ipv6() == local_addr.is_ipv6() && !ip.is_loopback() && !is_fake_ip(ip);
    }
    true
}

fn format_reqwest_error(err: reqwest::Error) -> String {
    let sanitized = err.without_url();
    let mut parts = vec![scrub_urls_in_error_text(&sanitized.to_string())];
    let mut current = std::error::Error::source(&sanitized);
    while let Some(source) = current {
        let cleaned = scrub_urls_in_error_text(&source.to_string());
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
        current = source.source();
    }
    parts.join(": ")
}

fn scrub_urls_in_error_text(text: &str) -> String {
    if !text.contains("://") {
        return text.to_owned();
    }
    text.split_whitespace()
        .map(|token| {
            let trimmed = token.trim_matches(|ch: char| {
                matches!(
                    ch,
                    '(' | ')' | '[' | ']' | '"' | '\'' | '`' | ',' | ';' | ':'
                )
            });
            if let Ok(parsed) = reqwest::Url::parse(trimmed)
                && matches!(parsed.scheme(), "http" | "https")
            {
                token.replacen(trimmed, &scrub_webdav_url(trimmed), 1)
            } else {
                token.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

async fn read_response_bytes_bounded(
    mut resp: reqwest::Response,
    max_bytes: u64,
    context: &str,
) -> Result<Vec<u8>, SyncError> {
    if let Some(content_length) = resp.content_length()
        && content_length > max_bytes
    {
        return Err(SyncError::Backend(format!(
            "{context} exceeds maximum allowed size ({content_length} > {max_bytes} bytes)"
        )));
    }
    let capacity = usize::try_from(resp.content_length().unwrap_or(0).min(max_bytes))
        .unwrap_or(0)
        .min(1024 * 1024);
    let mut buf = Vec::with_capacity(capacity);
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        SyncError::Backend(format!(
            "failed to read {context}: {}",
            format_reqwest_error(err)
        ))
    })? {
        let next_len = (buf.len() as u64).saturating_add(chunk.len() as u64);
        if next_len > max_bytes {
            return Err(SyncError::Backend(format!(
                "{context} exceeds maximum allowed size ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_response_text_bounded(
    resp: reqwest::Response,
    max_bytes: u64,
    context: &str,
) -> Result<String, SyncError> {
    let bytes = read_response_bytes_bounded(resp, max_bytes, context).await?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()))
}

fn parse_timestamp_from_snapshot_id(id: &str) -> Option<u64> {
    let rest = id.strip_prefix("verve-backup-")?;
    let ts_str = rest.split('-').next()?;
    ts_str.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn webdav_debug_redacts_credentials_and_url_userinfo() {
        let endpoint = WebDavEndpoint::new(
            "https://urluser:urlpass@dav.example.com:8443/remote.php/dav?token=querysecret#frag",
            "alice",
            "super-secret-dav-pass",
            "/verve-backups",
        );
        let endpoint_debug = format!("{endpoint:?}");
        for forbidden in [
            "urluser",
            "urlpass",
            "querysecret",
            "frag",
            "alice",
            "super-secret-dav-pass",
        ] {
            assert!(
                !endpoint_debug.contains(forbidden),
                "WebDavEndpoint Debug leaked `{forbidden}`: {endpoint_debug}"
            );
        }
        assert!(endpoint_debug.contains("[REDACTED]"));
        assert!(endpoint_debug.contains("https://dav.example.com:8443/remote.php/dav"));

        let backend = WebDavBackend::new(endpoint).expect("build backend");
        let backend_debug = format!("{backend:?}");
        for forbidden in [
            "urluser",
            "urlpass",
            "querysecret",
            "frag",
            "alice",
            "super-secret-dav-pass",
        ] {
            assert!(
                !backend_debug.contains(forbidden),
                "WebDavBackend Debug leaked `{forbidden}`: {backend_debug}"
            );
        }
        assert!(backend_debug.contains("[REDACTED]"));
        assert!(backend_debug.contains("https://dav.example.com:8443/remote.php/dav"));
    }

    #[test]
    fn scrub_webdav_url_strips_userinfo_query_and_fragment() {
        assert_eq!(
            scrub_webdav_url(
                "https://alice:topsecret@dav.example.com:8443/dav/files?token=abc&sig=123#part"
            ),
            "https://dav.example.com:8443/dav/files"
        );
        assert_eq!(
            scrub_webdav_url("http://user:pw@[::1]:8080/dav/verve-backups/"),
            "http://[::1]:8080/dav/verve-backups/"
        );
        assert_eq!(
            scrub_webdav_url("https://user:pw@not a valid url/path?secret=1#frag"),
            "https://not a valid url/path"
        );
    }

    #[test]
    fn propfind_parser_handles_entities_cdata_namespaces_propstat_status_and_direct_children() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
  <d:response>
    <d:href>/dav/verve-backups/</d:href>
    <d:propstat>
      <d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/verve-backups/a&amp;b<![CDATA[_c]]>.verve-backup</d:href>
    <oc:href>/ignored/wrong-ns.verve-backup</oc:href>
    <d:propstat>
      <d:prop><d:getcontentlength>4096</d:getcontentlength></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
    <d:propstat>
      <d:prop><d:getcontentlength>99999</d:getcontentlength><d:resourcetype><d:collection/></d:resourcetype></d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/verve-backups/nested/child.verve-backup</d:href>
    <d:propstat>
      <d:prop><d:getcontentlength>123</d:getcontentlength></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        let col = vec!["dav".to_owned(), "verve-backups".to_owned()];
        let entries = parse_propfind_entries(xml, Some(&col)).expect("parse xml");
        assert_eq!(
            entries,
            vec![PropfindEntry {
                file_name: "a&b_c.verve-backup".into(),
                content_length: Some(4096),
            }]
        );
    }

    #[test]
    fn base_url_query_string_is_preserved_across_collection_and_file_urls() {
        let backend = WebDavBackend::new(WebDavEndpoint::new(
            "https://dav.example.com/dav/?token=abc&mode=1",
            "",
            "",
            "/verve-backups",
        ))
        .unwrap();
        assert_eq!(
            backend.root_probe_url(),
            "https://dav.example.com/dav/?token=abc&mode=1"
        );
        assert_eq!(
            backend.collection_url(),
            "https://dav.example.com/dav/verve-backups/?token=abc&mode=1"
        );
        assert_eq!(
            backend.file_url("snap.verve-backup"),
            "https://dav.example.com/dav/verve-backups/snap.verve-backup?token=abc&mode=1"
        );
    }

    async fn spawn_raw_http_server(raw_response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let resp = raw_response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock.write_all(&resp).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn webdav_errors_scrub_url_credentials_and_query() {
        let raw_resp = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail".to_vec();
        let (base, server) = spawn_raw_http_server(raw_resp).await;
        let host_port = base.strip_prefix("http://").unwrap();
        let endpoint = WebDavEndpoint::new(
            format!("http://bob:leakypass@{host_port}/dav?apikey=secretquery"),
            "alice",
            "basicpass",
            "/verve-backups",
        );
        let backend = WebDavBackend::new(endpoint).unwrap();

        let err = backend
            .pull_snapshot("verve-backup-1-deadbeef")
            .await
            .expect_err("HTTP 500 must fail");
        let msg = err.to_string();
        for forbidden in ["bob", "leakypass", "secretquery", "basicpass"] {
            assert!(
                !msg.contains(forbidden),
                "WebDAV error leaked `{forbidden}`: {msg}"
            );
        }
        assert!(msg.contains(host_port), "error should retain host: {msg}");

        server.abort();
    }

    #[tokio::test]
    async fn webdav_enforces_propfind_and_archive_response_size_limits() {
        // 1. Oversized Content-Length header rejected upfront for PROPFIND.
        let oversized_cl_resp = format!(
            "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_PROPFIND_RESPONSE_BYTES + 1
        )
        .into_bytes();
        let (base_cl, server_cl) = spawn_raw_http_server(oversized_cl_resp).await;
        let backend_cl = WebDavBackend::new(WebDavEndpoint::new(
            format!("{base_cl}/dav"),
            "",
            "",
            "/verve-backups",
        ))
        .unwrap();
        let err = backend_cl
            .list_snapshots()
            .await
            .expect_err("oversized PROPFIND Content-Length must be rejected");
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );
        server_cl.abort();

        // 2. Chunked PROPFIND body (no Content-Length) exceeding limit rejected during streaming.
        let chunk_payload = "x".repeat(256);
        let chunked_propfind = format!(
            "HTTP/1.1 207 Multi-Status\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            chunk_payload.len(),
            chunk_payload
        )
        .into_bytes();
        let (base_chunked, server_chunked) = spawn_raw_http_server(chunked_propfind).await;
        let backend_chunked = WebDavBackend::new(WebDavEndpoint::new(
            format!("{base_chunked}/dav"),
            "",
            "",
            "/verve-backups",
        ))
        .unwrap()
        .with_response_limits(128, 128);
        let err = backend_chunked
            .list_snapshots()
            .await
            .expect_err("oversized chunked PROPFIND body must be rejected");
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );
        server_chunked.abort();

        // 3. Chunked archive download exceeding limit rejected during streaming.
        let archive_payload = vec![b'A'; 256];
        let mut chunked_archive = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            archive_payload.len()
        )
        .into_bytes();
        chunked_archive.extend_from_slice(&archive_payload);
        chunked_archive.extend_from_slice(b"\r\n0\r\n\r\n");
        let (base_archive, server_archive) = spawn_raw_http_server(chunked_archive).await;
        let backend_archive = WebDavBackend::new(WebDavEndpoint::new(
            format!("{base_archive}/dav"),
            "",
            "",
            "/verve-backups",
        ))
        .unwrap()
        .with_response_limits(128, 128);
        let err = backend_archive
            .pull_snapshot("verve-backup-1-deadbeef")
            .await
            .expect_err("oversized archive download must be rejected");
        assert!(
            err.to_string().contains("exceeds maximum allowed size"),
            "unexpected error: {err}"
        );
        server_archive.abort();
    }

    #[tokio::test]
    async fn webdav_surfaces_error_source_chain_without_leaking_credentials() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 512];
            let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
            drop(sock);
        });

        let endpoint = WebDavEndpoint::new(
            format!("http://alice:TOPSECRET@{addr}/dav?token=MY_QUERY_SECRET"),
            "alice",
            "TOPSECRET",
            "/verve-backups",
        );
        let backend = WebDavBackend::new(endpoint).expect("build backend");
        let err = backend
            .test_connection()
            .await
            .expect_err("abrupt server drop must fail");
        let _ = server.await;

        let msg = err.to_string();
        assert!(!msg.contains("TOPSECRET"), "password must not leak: {msg}");
        assert!(
            !msg.contains("MY_QUERY_SECRET"),
            "query token must not leak: {msg}"
        );
        assert!(
            msg.contains("error sending request:") && !msg.ends_with("error sending request"),
            "WebDAV error must include underlying transport cause: {msg}"
        );
    }

    #[tokio::test]
    async fn webdav_direct_bypass_filters_fake_ips_and_connects_real_ip() {
        let (base_url, server) = spawn_raw_http_server(
            b"HTTP/1.1 207 Multi-Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )
        .await;
        let port = reqwest::Url::parse(&base_url)
            .expect("url")
            .port()
            .expect("port");
        let dns_lookup: WebDavDnsLookup = Arc::new(|host, want_ipv6| {
            Box::pin(async move {
                assert_eq!(host, "dav-bypass.invalid");
                assert!(!want_ipv6);
                vec![
                    "198.18.0.185".parse().unwrap(),
                    "127.0.0.1".parse().unwrap(),
                ]
            })
        });
        let backend = WebDavBackend::new_with_direct_bypass(
            WebDavEndpoint::new(
                format!("http://dav-bypass.invalid:{port}/dav"),
                "",
                "",
                "/verve-backups",
            ),
            Some(WebDavDirectBypass {
                local_addr: "127.0.0.1".parse().unwrap(),
                dns_lookup: Some(dns_lookup),
            }),
        )
        .expect("build backend");
        backend
            .test_connection()
            .await
            .expect("direct bypass WebDAV probe should succeed");
        server.abort();
    }

    #[test]
    fn parse_timestamp_from_snapshot_id_accepts_auto_suffix() {
        assert_eq!(
            parse_timestamp_from_snapshot_id("verve-backup-1760000123-deadbeef-auto"),
            Some(1_760_000_123)
        );
        assert_eq!(
            parse_timestamp_from_snapshot_id("verve-backup-1760000123-deadbeef"),
            Some(1_760_000_123)
        );
    }

    #[tokio::test]
    async fn webdav_put_http_507_maps_to_insufficient_storage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let resp: &[u8] = if req.starts_with("PROPFIND ") {
                        b"HTTP/1.1 207 Multi-Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else {
                        b"HTTP/1.1 507 Insufficient Storage\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = stream.write_all(resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let endpoint = WebDavEndpoint::new(
            format!("http://127.0.0.1:{}/dav", addr.port()),
            "",
            "",
            "/verve-backups",
        );
        let backend = WebDavBackend::new(endpoint).expect("build backend");
        let meta = BackupMeta {
            id: "verve-backup-1760000123-deadbeef-auto".into(),
            created_at_unix_secs: 1_760_000_123,
            size_bytes: 4,
            checksum_sha256: "deadbeef".into(),
        };
        let err = backend
            .push_snapshot(b"test", &meta)
            .await
            .expect_err("HTTP 507 must fail with InsufficientStorage");
        server.abort();

        assert!(
            matches!(err, SyncError::InsufficientStorage(ref detail) if detail.contains("507")),
            "expected SyncError::InsufficientStorage(507), got: {err:?}"
        );
    }
}
