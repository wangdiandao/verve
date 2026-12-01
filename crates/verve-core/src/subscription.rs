//! Remote subscription fetching, response header parsing, deep-link parsing, and YAML validation.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use percent_encoding::percent_decode_str;

use crate::error::CoreError;

const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(20);
const SUBSCRIPTION_USER_AGENT: &str = concat!("Verve/", env!("CARGO_PKG_VERSION"), " (clash.meta)");
const MAX_PROFILE_ID_LEN: usize = 32;

/// Maximum permitted HTTP response body size when downloading a remote subscription (`16 MiB`).
pub const MAX_SUBSCRIPTION_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Parsed traffic usage and expiration metadata from the `subscription-userinfo` response header.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubscriptionUserInfo {
    /// Uploaded bytes reported by the subscription provider.
    pub upload_bytes: u64,
    /// Downloaded bytes reported by the subscription provider.
    pub download_bytes: u64,
    /// Total quota allowance in bytes, if finite and reported.
    pub total_bytes: Option<u64>,
    /// Subscription expiration Unix timestamp in seconds, if finite and reported.
    pub expire_unix_secs: Option<i64>,
}

/// Result of fetching and validating a remote YAML subscription profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedSubscription {
    /// Validated raw YAML profile document.
    pub raw_yaml: String,
    /// Optional suggested display name extracted from HTTP headers or URL.
    pub suggested_name: Option<String>,
    /// Optional subscription traffic/expiration metadata extracted from `subscription-userinfo`.
    pub usage: Option<SubscriptionUserInfo>,
}

/// Extended remote subscription fetch result carrying optional CVR-compatible header metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedSubscriptionDetails {
    /// Core validated YAML payload, name hint, and traffic usage.
    pub subscription: FetchedSubscription,
    /// Optional automatic update interval in minutes converted from `profile-update-interval` (hours).
    pub update_interval_mins: Option<u32>,
    /// Optional provider homepage URL extracted from `profile-web-page-url`.
    pub web_page_url: Option<String>,
}

impl From<FetchedSubscription> for FetchedSubscriptionDetails {
    fn from(subscription: FetchedSubscription) -> Self {
        Self {
            subscription,
            update_interval_mins: None,
            web_page_url: None,
        }
    }
}

/// Parsed `clash://` or `clash-verge://` deep-link subscription import request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepLinkImportRequest {
    /// Target `http://` or `https://` subscription URL decoded from the `url` query parameter.
    pub url: String,
    /// Optional human-readable profile display name decoded from the `name` query parameter.
    pub name: Option<String>,
}

/// HTTP request options applied when downloading a remote subscription profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOptions {
    /// Whether to route the request through the local Verve proxy (`http://127.0.0.1:{proxy_port}`).
    pub use_proxy: bool,
    /// Local HTTP/mixed proxy port used when `use_proxy` is `true`.
    pub proxy_port: u16,
    /// Optional custom `User-Agent` header overriding the default Verve agent string.
    pub user_agent: Option<String>,
    /// Maximum HTTP request duration before timing out.
    pub timeout: Duration,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            use_proxy: false,
            proxy_port: 7897,
            user_agent: None,
            timeout: SUBSCRIPTION_TIMEOUT,
        }
    }
}

/// Async abstraction for downloading and validating remote subscription profiles.
pub trait SubscriptionFetcher: Send + Sync {
    /// Fetches a remote subscription document from `url`, parses metadata headers, and validates YAML.
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>>;

    /// Fetches a remote subscription document from `url` using explicit [`FetchOptions`].
    fn fetch_with_options<'a>(
        &'a self,
        url: &'a str,
        _options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        self.fetch(url)
    }

    /// Fetches a remote subscription document along with extended CVR metadata headers
    /// (`profile-update-interval`, `profile-web-page-url`).
    fn fetch_detailed_with_options<'a>(
        &'a self,
        url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
    {
        Box::pin(async move {
            let subscription = self.fetch_with_options(url, options).await?;
            Ok(FetchedSubscriptionDetails::from(subscription))
        })
    }
}

/// Production [`SubscriptionFetcher`] backed by `reqwest` over `rustls-tls`.
///
/// The default direct HTTP client is initialized lazily on first use with `.no_proxy()` so
/// desktop cold start pays zero TLS/root-certificate setup cost and direct fetches never loop
/// through the OS system proxy.
#[derive(Debug, Clone)]
pub struct ReqwestSubscriptionFetcher {
    client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for ReqwestSubscriptionFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestSubscriptionFetcher {
    /// Creates a new [`ReqwestSubscriptionFetcher`] with a lazy 20s-timeout direct client and Mihomo-compatible User-Agent.
    pub fn new() -> Self {
        Self {
            client: Arc::new(OnceLock::new()),
        }
    }

    fn default_client(&self) -> &reqwest::Client {
        self.client.get_or_init(|| {
            reqwest::Client::builder()
                .timeout(SUBSCRIPTION_TIMEOUT)
                .user_agent(SUBSCRIPTION_USER_AGENT)
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
    }

    fn build_client(&self, options: &FetchOptions) -> Result<reqwest::Client, CoreError> {
        let custom_ua = options
            .user_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if !options.use_proxy && custom_ua.is_none() && options.timeout == SUBSCRIPTION_TIMEOUT {
            return Ok(self.default_client().clone());
        }

        let mut builder = reqwest::Client::builder()
            .timeout(options.timeout)
            .user_agent(custom_ua.unwrap_or(SUBSCRIPTION_USER_AGENT));

        if options.use_proxy {
            let proxy_url = format!("http://127.0.0.1:{}", options.proxy_port);
            let proxy = reqwest::Proxy::all(&proxy_url).map_err(|err| {
                CoreError::Subscription(format!("invalid local proxy `{proxy_url}`: {err}"))
            })?;
            builder = builder.proxy(proxy);
        } else {
            builder = builder.no_proxy();
        }

        builder
            .build()
            .map_err(|err| CoreError::Subscription(format!("failed to build HTTP client: {err}")))
    }
}

impl SubscriptionFetcher for ReqwestSubscriptionFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let options = FetchOptions::default();
            self.fetch_with_options(url, &options).await
        })
    }

    fn fetch_with_options<'a>(
        &'a self,
        url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscription, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            let detailed = self.fetch_detailed_with_options(url, options).await?;
            Ok(detailed.subscription)
        })
    }

    fn fetch_detailed_with_options<'a>(
        &'a self,
        url: &'a str,
        options: &'a FetchOptions,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedSubscriptionDetails, CoreError>> + Send + 'a>>
    {
        Box::pin(async move {
            let trimmed = url.trim();
            if !is_supported_http_url(trimmed) {
                return Err(CoreError::InvalidInput(
                    "subscription URL must start with http:// or https://".into(),
                ));
            }

            let client = self.build_client(options)?;
            let response =
                client.get(trimmed).send().await.map_err(|err| {
                    CoreError::Subscription(format!("HTTP request failed: {err}"))
                })?;

            let status = response.status();
            if !status.is_success() {
                return Err(CoreError::Subscription(format!(
                    "subscription server returned HTTP {status}"
                )));
            }

            let headers = response.headers();
            let userinfo_header = header_to_str(headers, "subscription-userinfo")
                .or_else(|| header_to_str(headers, "x-oss-meta-subscription-userinfo"));
            let profile_title = header_to_str(headers, "profile-title");
            let content_disposition = header_to_str(headers, "content-disposition");
            let update_interval_mins = header_to_str(headers, "profile-update-interval")
                .and_then(parse_profile_update_interval_mins);
            let web_page_url =
                header_to_str(headers, "profile-web-page-url").and_then(parse_profile_web_page_url);

            let usage = userinfo_header.and_then(parse_subscription_userinfo);
            let suggested_name = infer_profile_name(trimmed, profile_title, content_disposition);

            let bytes = read_response_bytes_capped(response, MAX_SUBSCRIPTION_BODY_BYTES)
                .await
                .map_err(CoreError::Subscription)?;
            let raw_yaml = String::from_utf8(bytes).map_err(|err| {
                CoreError::Subscription(format!("subscription response is not valid UTF-8: {err}"))
            })?;

            validate_profile_yaml(&raw_yaml)?;

            Ok(FetchedSubscriptionDetails {
                subscription: FetchedSubscription {
                    raw_yaml,
                    suggested_name,
                    usage,
                },
                update_interval_mins,
                web_page_url,
            })
        })
    }
}

/// Reads an HTTP response body incrementally while enforcing a strict maximum byte ceiling.
pub(crate) async fn read_response_bytes_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(declared_len) = response.content_length()
        && declared_len > max_bytes as u64
    {
        return Err(format!(
            "response body size ({declared_len} bytes) exceeds limit of {max_bytes} bytes"
        ));
    }

    let initial_cap = response
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(max_bytes).min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_cap);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("failed to read response body: {err}"))?
    {
        let next_len = buf.len().saturating_add(chunk.len());
        if next_len > max_bytes {
            return Err(format!(
                "response body exceeded maximum allowed size of {max_bytes} bytes"
            ));
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

fn header_to_str<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn is_supported_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") && url.len() > "http://".len())
        || (lower.starts_with("https://") && url.len() > "https://".len())
}

/// Parses a `profile-update-interval` header (integer hours) into update interval minutes.
pub fn parse_profile_update_interval_mins(header: &str) -> Option<u32> {
    let hours = header.trim().parse::<u32>().ok()?;
    if hours == 0 {
        return None;
    }
    hours.checked_mul(60)
}

/// Validates and normalizes a `profile-web-page-url` HTTP header value (`http://` or `https://`).
pub fn parse_profile_web_page_url(header: &str) -> Option<String> {
    let trimmed = header.trim();
    is_supported_http_url(trimmed).then(|| trimmed.to_owned())
}

/// Parses a `clash://install-config?url=...&name=...` or `clash-verge://install-config?...`
/// deep-link URL into a validated [`DeepLinkImportRequest`].
pub fn parse_deep_link_import_url(raw: &str) -> Result<DeepLinkImportRequest, CoreError> {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(CoreError::InvalidInput(
            "deep-link URL must include a scheme (`clash://` or `clash-verge://`)".into(),
        ));
    };

    if !scheme.eq_ignore_ascii_case("clash") && !scheme.eq_ignore_ascii_case("clash-verge") {
        return Err(CoreError::InvalidInput(format!(
            "unsupported deep-link scheme `{scheme}`"
        )));
    }

    let (authority_and_path, query) = rest.split_once('?').ok_or_else(|| {
        CoreError::InvalidInput("deep-link URL is missing query parameters".into())
    })?;
    let action = authority_and_path.trim_matches('/');
    if !action.eq_ignore_ascii_case("install-config") {
        return Err(CoreError::InvalidInput(format!(
            "unsupported deep-link action `{action}` (expected `install-config`)"
        )));
    }

    let query = query.split('#').next().unwrap_or(query);
    let mut subscription_url: Option<String> = None;
    let mut name: Option<String> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode_query_component(raw_key);
        let val = decode_query_component(raw_val);
        let val_trimmed = val.trim();
        if val_trimmed.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("url") {
            subscription_url = Some(val_trimmed.to_owned());
        } else if key.eq_ignore_ascii_case("name") {
            name = Some(val_trimmed.to_owned());
        }
    }

    let url = subscription_url.ok_or_else(|| {
        CoreError::InvalidInput("deep-link URL is missing required `url` parameter".into())
    })?;
    if !is_supported_http_url(&url) {
        return Err(CoreError::InvalidInput(
            "deep-link `url` parameter must start with http:// or https://".into(),
        ));
    }

    Ok(DeepLinkImportRequest { url, name })
}

fn decode_query_component(raw: &str) -> String {
    let plus_as_space = raw.replace('+', " ");
    percent_decode_str(&plus_as_space)
        .decode_utf8_lossy()
        .into_owned()
}

/// Parses a Clash/Mihomo `subscription-userinfo` HTTP header value.
///
/// Expects semicolon-separated `key=value` tokens such as
/// `"upload=123; download=456; total=1073741824; expire=1800000000"`.
pub fn parse_subscription_userinfo(header: &str) -> Option<SubscriptionUserInfo> {
    let mut upload_bytes = 0u64;
    let mut download_bytes = 0u64;
    let mut total_bytes: Option<u64> = None;
    let mut expire_unix_secs: Option<i64> = None;
    let mut matched_any = false;

    for part in header.split(';') {
        let Some((raw_key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();
        match key.as_str() {
            "upload" => {
                if let Ok(parsed) = val.parse::<u64>() {
                    upload_bytes = parsed;
                    matched_any = true;
                }
            }
            "download" => {
                if let Ok(parsed) = val.parse::<u64>() {
                    download_bytes = parsed;
                    matched_any = true;
                }
            }
            "total" => {
                if let Ok(parsed) = val.parse::<u64>() {
                    total_bytes = (parsed > 0).then_some(parsed);
                    matched_any = true;
                }
            }
            "expire" => {
                if let Ok(parsed) = val.parse::<i64>() {
                    expire_unix_secs = (parsed > 0).then_some(parsed);
                    matched_any = true;
                }
            }
            _ => {}
        }
    }

    matched_any.then_some(SubscriptionUserInfo {
        upload_bytes,
        download_bytes,
        total_bytes,
        expire_unix_secs,
    })
}

/// Infers a human-readable profile name from `profile-title`, `content-disposition`, or `url`.
pub fn infer_profile_name(
    url: &str,
    profile_title: Option<&str>,
    content_disposition: Option<&str>,
) -> Option<String> {
    if let Some(title) = profile_title.and_then(decode_profile_title) {
        return Some(title);
    }

    if let Some(filename) = content_disposition.and_then(parse_content_disposition_filename) {
        let cleaned = strip_yaml_extension(&filename);
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }

    infer_name_from_url(url)
}

fn decode_profile_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(encoded) = trimmed
        .strip_prefix("base64:")
        .or_else(|| trimmed.strip_prefix("BASE64:"))
    {
        if let Some(decoded) = decode_base64_utf8(encoded.trim()) {
            let clean = decoded.trim();
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
        return None;
    }

    Some(trimmed.to_owned())
}

fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(input.len() * 3 / 4);
    let mut accum: u32 = 0;
    let mut bits: u8 = 0;

    for byte in input.bytes() {
        if byte.is_ascii_whitespace() || byte == b'=' {
            continue;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        accum = (accum << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push(((accum >> bits) & 0xFF) as u8);
        }
    }

    String::from_utf8(buf).ok()
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    let mut fallback: Option<String> = None;

    for part in header.split(';').skip(1) {
        let Some((raw_key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();

        if key == "filename*" {
            let unquoted = val.trim_matches('"');
            let encoded = unquoted.split_once("''").map_or(unquoted, |(_, rhs)| rhs);
            let decoded = percent_decode_str(encoded)
                .decode_utf8_lossy()
                .trim()
                .to_owned();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        } else if key == "filename" {
            let unquoted = val.trim_matches('"').trim();
            if !unquoted.is_empty() {
                let decoded = percent_decode_str(unquoted)
                    .decode_utf8_lossy()
                    .trim()
                    .to_owned();
                if !decoded.is_empty() {
                    fallback = Some(decoded);
                }
            }
        }
    }

    fallback
}

fn infer_name_from_url(url: &str) -> Option<String> {
    let without_scheme = url
        .trim()
        .split_once("://")
        .map_or(url.trim(), |(_, rest)| rest);
    let without_query = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(without_scheme);

    let mut segments = without_query.split('/');
    let host_port = segments.next()?.trim();

    let last_segment = segments.rfind(|seg| !seg.trim().is_empty()).map(|seg| {
        percent_decode_str(seg)
            .decode_utf8_lossy()
            .trim()
            .to_owned()
    });

    if let Some(seg) = last_segment {
        let cleaned = strip_yaml_extension(&seg);
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }

    let host = host_port
        .rsplit_once('@')
        .map_or(host_port, |(_, h)| h)
        .split(':')
        .next()
        .unwrap_or(host_port)
        .trim();
    (!host.is_empty()).then(|| host.to_owned())
}

fn strip_yaml_extension(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.len() >= 5 && trimmed[trimmed.len() - 5..].eq_ignore_ascii_case(".yaml") {
        trimmed[..trimmed.len() - 5].trim()
    } else if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".yml") {
        trimmed[..trimmed.len() - 4].trim()
    } else {
        trimmed
    }
}

/// Validates that `raw_yaml` is non-empty and parses as a YAML mapping document.
pub fn validate_profile_yaml(raw_yaml: &str) -> Result<(), CoreError> {
    if raw_yaml.trim().is_empty() {
        return Err(CoreError::Subscription(
            "subscription response body is empty".into(),
        ));
    }

    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(raw_yaml).map_err(|err| {
        CoreError::Subscription(format!("invalid YAML subscription document: {err}"))
    })?;

    if !parsed.is_mapping() {
        return Err(CoreError::Subscription(
            "subscription YAML root must be a mapping".into(),
        ));
    }

    Ok(())
}

/// Generates a filesystem-safe, unique lowercase profile identifier derived from `name_or_url`.
pub fn generate_profile_id(name_or_url: &str, existing_ids: &[&str]) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;

    for ch in name_or_url.chars() {
        if slug.len() >= MAX_PROFILE_ID_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }

    let base = slug.trim_matches('-');
    let base = if base.is_empty() { "profile" } else { base };

    if !existing_ids.contains(&base) {
        return base.to_owned();
    }

    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing_ids.contains(&candidate.as_str()) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subscription_userinfo_header() {
        let parsed = parse_subscription_userinfo(
            "upload=1048576; download=2097152; total=10737418240; expire=1800000000",
        )
        .expect("valid userinfo must parse");
        assert_eq!(parsed.upload_bytes, 1_048_576);
        assert_eq!(parsed.download_bytes, 2_097_152);
        assert_eq!(parsed.total_bytes, Some(10_737_418_240));
        assert_eq!(parsed.expire_unix_secs, Some(1_800_000_000));

        let unlimited = parse_subscription_userinfo("upload=10; download=20; total=0; expire=0")
            .expect("zero total/expire must parse as None");
        assert_eq!(unlimited.upload_bytes, 10);
        assert_eq!(unlimited.download_bytes, 20);
        assert_eq!(unlimited.total_bytes, None);
        assert_eq!(unlimited.expire_unix_secs, None);

        assert_eq!(parse_subscription_userinfo("unrelated=abc"), None);
    }

    #[test]
    fn parses_cvr_update_interval_and_web_page_url_headers() {
        assert_eq!(parse_profile_update_interval_mins("24"), Some(1440));
        assert_eq!(parse_profile_update_interval_mins(" 6 "), Some(360));
        assert_eq!(parse_profile_update_interval_mins("0"), None);
        assert_eq!(parse_profile_update_interval_mins("abc"), None);

        assert_eq!(
            parse_profile_web_page_url(" https://panel.example.com/user "),
            Some("https://panel.example.com/user".into())
        );
        assert_eq!(parse_profile_web_page_url("javascript:alert(1)"), None);
    }

    #[test]
    fn parses_clash_and_clash_verge_deep_link_urls() {
        let req = parse_deep_link_import_url(
            "clash://install-config?url=https%3A%2F%2Fsub.example.com%2Fsub%3Ftoken%3Dabc&name=Work%20VPN",
        )
        .expect("valid clash:// deep link must parse");
        assert_eq!(req.url, "https://sub.example.com/sub?token=abc");
        assert_eq!(req.name.as_deref(), Some("Work VPN"));

        let req2 = parse_deep_link_import_url(
            "CLASH-VERGE://install-config?url=http%3A%2F%2Flocal.sub%2Fcfg.yaml",
        )
        .expect("valid clash-verge:// deep link must parse");
        assert_eq!(req2.url, "http://local.sub/cfg.yaml");
        assert_eq!(req2.name, None);

        assert!(parse_deep_link_import_url("https://example.com").is_err());
        assert!(parse_deep_link_import_url("clash://unknown?url=https://a.example").is_err());
        assert!(
            parse_deep_link_import_url("clash://install-config?url=file:///etc/passwd").is_err()
        );
        assert!(parse_deep_link_import_url("clash://install-config?name=NoUrl").is_err());
    }

    #[test]
    fn infers_profile_name_with_header_and_url_fallbacks() {
        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                Some("My Provider"),
                Some("attachment; filename=\"ignored.yaml\"")
            ),
            Some("My Provider".into())
        );

        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                Some("base64:VmVydmUgU3Vi"),
                None
            ),
            Some("Verve Sub".into())
        );

        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                None,
                Some("attachment; filename*=UTF-8''Work%20Nodes.yaml")
            ),
            Some("Work Nodes".into())
        );

        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/api/v1/hk-fast.yml?token=secret",
                None,
                None
            ),
            Some("hk-fast".into())
        );

        assert_eq!(
            infer_profile_name("https://sub.example.com/?token=123", None, None),
            Some("sub.example.com".into())
        );
    }

    #[test]
    fn validates_profile_yaml_mapping() {
        assert!(validate_profile_yaml("mixed-port: 7897\nrules:\n  - MATCH,DIRECT\n").is_ok());
        assert!(validate_profile_yaml("   \n").is_err());
        assert!(validate_profile_yaml("- just\n- a\n- sequence\n").is_err());
        assert!(validate_profile_yaml("proxies:\n  - [unclosed\n").is_err());
    }

    #[test]
    fn generates_safe_unique_profile_ids() {
        assert_eq!(
            generate_profile_id("Work VPN (Tokyo)", &[]),
            "work-vpn-tokyo"
        );
        assert_eq!(
            generate_profile_id("Work VPN (Tokyo)", &["work-vpn-tokyo"]),
            "work-vpn-tokyo-2"
        );
        assert_eq!(
            generate_profile_id("Work VPN (Tokyo)", &["work-vpn-tokyo", "work-vpn-tokyo-2"]),
            "work-vpn-tokyo-3"
        );
        assert_eq!(generate_profile_id("中文订阅", &[]), "profile");
        assert_eq!(generate_profile_id("中文订阅", &["profile"]), "profile-2");
    }
}
