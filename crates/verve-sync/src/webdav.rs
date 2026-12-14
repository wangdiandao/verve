//! RFC 4918 WebDAV [`BackupBackend`] built over `reqwest` and `quick-xml`.
//!
//! Compatible with Nextcloud, OwnCloud, Jianguoyun, Alist, nginx/Apache `mod_dav`, and
//! any standard WebDAV server supporting HTTP Basic Auth, `MKCOL`, `PROPFIND`, `PUT`, `GET`,
//! and `DELETE`.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::{Client, Method, StatusCode};

use crate::{BackupBackend, BackupMeta, SyncError, validate_snapshot_id};

const ARCHIVE_EXT: &str = ".verve-backup";
const META_EXT: &str = ".meta.json";
const DEFAULT_WEBDAV_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Per-request HTTP timeout.
    pub timeout: Duration,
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
        f.debug_struct("WebDavEndpoint")
            .field("url", &scrubbed_url)
            .field("username", &redacted_username)
            .field("password", &redacted_password)
            .field("remote_dir", &self.remote_dir)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl WebDavEndpoint {
    /// Creates a [`WebDavEndpoint`] with default 30-second request timeout.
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
        }
    }
}

/// WebDAV backup backend implementing [`BackupBackend`].
#[derive(Clone)]
pub struct WebDavBackend {
    client: Client,
    base_url: String,
    remote_segments: Vec<String>,
    username: String,
    password: String,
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
            .field("max_propfind_bytes", &self.max_propfind_bytes)
            .field("max_archive_bytes", &self.max_archive_bytes)
            .finish()
    }
}

impl WebDavBackend {
    /// Validates `endpoint` and constructs a ready-to-use [`WebDavBackend`].
    pub fn new(endpoint: WebDavEndpoint) -> Result<Self, SyncError> {
        let base_url = endpoint.url.trim().trim_end_matches('/').to_owned();
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(SyncError::InvalidConfig(
                "WebDAV URL must start with http:// or https://".into(),
            ));
        }

        let remote_segments = normalize_remote_segments(&endpoint.remote_dir)?;
        let timeout = if endpoint.timeout.is_zero() {
            DEFAULT_WEBDAV_TIMEOUT
        } else {
            endpoint.timeout
        };
        let client = Client::builder()
            .timeout(timeout)
            .user_agent(format!("verve/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| {
                SyncError::Backend(format!("failed to build WebDAV HTTP client: {err}"))
            })?;

        Ok(Self {
            client,
            base_url,
            remote_segments,
            username: endpoint.username.trim().to_owned(),
            password: endpoint.password,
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

    /// Verifies server reachability and credentials using a `PROPFIND Depth: 0` probe.
    pub async fn test_connection(&self) -> Result<(), SyncError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method");
        let probe_url = format!("{}/", self.base_url);
        let resp = self
            .apply_auth(
                self.client
                    .request(propfind, &probe_url)
                    .header("Depth", "0")
                    .header("Content-Type", "application/xml; charset=utf-8")
                    .body(PROPFIND_BODY),
            )
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV connection to `{}` failed: {}",
                    scrub_webdav_url(&probe_url),
                    format_reqwest_error(err)
                ))
            })?;

        let status = resp.status();
        if status.is_success() || status == StatusCode::MULTI_STATUS {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(SyncError::Backend(format!(
                "WebDAV authentication failed (HTTP {})",
                status.as_u16()
            )));
        }

        // Fallback to OPTIONS for minimal servers that reject PROPFIND on root.
        let options_resp = self
            .apply_auth(self.client.request(Method::OPTIONS, &probe_url))
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV OPTIONS probe to `{}` failed: {}",
                    scrub_webdav_url(&probe_url),
                    format_reqwest_error(err)
                ))
            })?;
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

    /// Ensures the configured remote backup directory hierarchy exists via `MKCOL`.
    pub async fn ensure_remote_dir(&self) -> Result<(), SyncError> {
        if self.remote_segments.is_empty() {
            return Ok(());
        }
        let mkcol = Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP method");
        let mut current = self.base_url.clone();
        for segment in &self.remote_segments {
            current.push('/');
            current.push_str(&encode_segment(segment));
            let resp = self
                .apply_auth(self.client.request(mkcol.clone(), &current))
                .send()
                .await
                .map_err(|err| {
                    SyncError::Backend(format!(
                        "WebDAV MKCOL `{}` failed: {}",
                        scrub_webdav_url(&current),
                        format_reqwest_error(err)
                    ))
                })?;

            let status = resp.status();
            // 201 Created, 200 OK, 405 Method Not Allowed (already exists), 301/302 redirect.
            if status.is_success()
                || status == StatusCode::METHOD_NOT_ALLOWED
                || status.is_redirection()
            {
                continue;
            }
            return Err(SyncError::Backend(format!(
                "WebDAV MKCOL `{}` returned HTTP {}",
                scrub_webdav_url(&current),
                status.as_u16()
            )));
        }
        Ok(())
    }

    fn collection_url(&self) -> String {
        let mut url = self.base_url.clone();
        for segment in &self.remote_segments {
            url.push('/');
            url.push_str(&encode_segment(segment));
        }
        url.push('/');
        url
    }

    fn file_url(&self, file_name: &str) -> String {
        format!("{}{}", self.collection_url(), encode_segment(file_name))
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.username.is_empty() && self.password.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        }
    }

    async fn fetch_meta_file(&self, file_name: &str) -> Option<BackupMeta> {
        let url = self.file_url(file_name);
        let resp = self.apply_auth(self.client.get(&url)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = read_response_bytes_bounded(
            resp,
            MAX_META_RESPONSE_BYTES,
            "WebDAV snapshot metadata response",
        )
        .await
        .ok()?;
        serde_json::from_slice::<BackupMeta>(&bytes).ok()
    }
}

impl BackupBackend for WebDavBackend {
    async fn list_snapshots(&self) -> Result<Vec<BackupMeta>, SyncError> {
        let propfind = Method::from_bytes(b"PROPFIND").expect("PROPFIND is a valid HTTP method");
        let url = self.collection_url();
        let resp = self
            .apply_auth(
                self.client
                    .request(propfind, &url)
                    .header("Depth", "1")
                    .header("Content-Type", "application/xml; charset=utf-8")
                    .body(PROPFIND_BODY),
            )
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV PROPFIND `{}` failed: {}",
                    scrub_webdav_url(&url),
                    format_reqwest_error(err)
                ))
            })?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !(status.is_success() || status == StatusCode::MULTI_STATUS) {
            return Err(SyncError::Backend(format!(
                "WebDAV PROPFIND `{}` failed with HTTP {}",
                scrub_webdav_url(&url),
                status.as_u16()
            )));
        }

        let body = read_response_text_bounded(
            resp,
            self.max_propfind_bytes,
            "WebDAV PROPFIND response body",
        )
        .await?;
        let entries = parse_propfind_entries(&body)?;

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
        for (id, content_length) in archives {
            let meta = if let Some(meta_file_name) = meta_files.get(&id) {
                self.fetch_meta_file(meta_file_name).await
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
            .apply_auth(
                self.client
                    .put(&archive_url)
                    .header("Content-Type", "application/octet-stream")
                    .body(archive.to_vec()),
            )
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV PUT `{}` failed: {}",
                    scrub_webdav_url(&archive_url),
                    format_reqwest_error(err)
                ))
            })?;

        if !put_archive.status().is_success() {
            return Err(SyncError::Backend(format!(
                "WebDAV PUT `{}` returned HTTP {}",
                scrub_webdav_url(&archive_url),
                put_archive.status().as_u16()
            )));
        }

        let meta_json = serde_json::to_vec_pretty(meta).map_err(|err| {
            SyncError::Backend(format!("failed to serialize snapshot metadata: {err}"))
        })?;
        let meta_url = self.file_url(&format!("{}{META_EXT}", meta.id));
        let put_meta = self
            .apply_auth(
                self.client
                    .put(&meta_url)
                    .header("Content-Type", "application/json")
                    .body(meta_json),
            )
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV PUT `{}` failed: {}",
                    scrub_webdav_url(&meta_url),
                    format_reqwest_error(err)
                ))
            })?;

        if !put_meta.status().is_success() {
            return Err(SyncError::Backend(format!(
                "WebDAV PUT `{}` returned HTTP {}",
                scrub_webdav_url(&meta_url),
                put_meta.status().as_u16()
            )));
        }

        Ok(())
    }

    async fn pull_snapshot(&self, id: &str) -> Result<Vec<u8>, SyncError> {
        validate_snapshot_id(id)?;
        let archive_url = self.file_url(&format!("{id}{ARCHIVE_EXT}"));
        let resp = self
            .apply_auth(self.client.get(&archive_url))
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV GET `{}` failed: {}",
                    scrub_webdav_url(&archive_url),
                    format_reqwest_error(err)
                ))
            })?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(SyncError::NotFound(id.to_owned()));
        }
        if !status.is_success() {
            return Err(SyncError::Backend(format!(
                "WebDAV GET `{}` returned HTTP {}",
                scrub_webdav_url(&archive_url),
                status.as_u16()
            )));
        }

        read_response_bytes_bounded(resp, self.max_archive_bytes, "WebDAV snapshot archive body")
            .await
    }

    async fn delete_snapshot(&self, id: &str) -> Result<(), SyncError> {
        validate_snapshot_id(id)?;
        let archive_url = self.file_url(&format!("{id}{ARCHIVE_EXT}"));
        let resp = self
            .apply_auth(self.client.delete(&archive_url))
            .send()
            .await
            .map_err(|err| {
                SyncError::Backend(format!(
                    "WebDAV DELETE `{}` failed: {}",
                    scrub_webdav_url(&archive_url),
                    format_reqwest_error(err)
                ))
            })?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(SyncError::NotFound(id.to_owned()));
        }
        if !status.is_success() {
            return Err(SyncError::Backend(format!(
                "WebDAV DELETE `{}` returned HTTP {}",
                scrub_webdav_url(&archive_url),
                status.as_u16()
            )));
        }

        // Best-effort removal of sidecar metadata file.
        let meta_url = self.file_url(&format!("{id}{META_EXT}"));
        let _ = self.apply_auth(self.client.delete(&meta_url)).send().await;

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PropfindEntry {
    file_name: String,
    content_length: Option<u64>,
}

fn parse_propfind_entries(xml: &str) -> Result<Vec<PropfindEntry>, SyncError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut entries = Vec::new();
    let mut in_response = false;
    let mut current_tag: Option<String> = None;
    let mut current_href: Option<String> = None;
    let mut current_length: Option<u64> = None;
    let mut is_collection = false;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref ev)) => {
                let local = local_name(ev.name().as_ref());
                match local.as_str() {
                    "response" => {
                        in_response = true;
                        current_href = None;
                        current_length = None;
                        is_collection = false;
                    }
                    "collection" if in_response => {
                        is_collection = true;
                    }
                    "href" | "getcontentlength" if in_response => {
                        current_tag = Some(local);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref ev)) => {
                let local = local_name(ev.name().as_ref());
                if in_response && local == "collection" {
                    is_collection = true;
                }
            }
            Ok(Event::Text(ev)) => {
                if let Some(tag) = current_tag.as_deref() {
                    let text = ev.xml10_content();
                    match tag {
                        "href" => {
                            current_href = Some(text.into_owned());
                        }
                        "getcontentlength" => {
                            current_length = text.trim().parse::<u64>().ok();
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref ev)) => {
                let local = local_name(ev.name().as_ref());
                if local == "response" && in_response {
                    if !is_collection
                        && let Some(href) = current_href.take()
                        && let Some(file_name) = extract_file_name_from_href(&href)
                    {
                        entries.push(PropfindEntry {
                            file_name,
                            content_length: current_length,
                        });
                    }
                    in_response = false;
                    current_tag = None;
                } else if current_tag.as_deref() == Some(local.as_str()) {
                    current_tag = None;
                }
            }
            Ok(Event::Eof) => break,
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

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_ascii_lowercase()
}

fn extract_file_name_from_href(href: &str) -> Option<String> {
    let trimmed = href.trim();
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let last = without_query.rsplit('/').next()?;
    if last.is_empty() {
        return None;
    }
    let decoded = percent_decode_str(last).decode_utf8_lossy().into_owned();
    (!decoded.is_empty()).then_some(decoded)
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

fn format_reqwest_error(err: reqwest::Error) -> String {
    err.without_url().to_string()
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
}
