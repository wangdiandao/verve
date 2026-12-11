//! Remote subscription fetching, response header parsing, deep-link parsing, and YAML validation.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use percent_encoding::percent_decode_str;

use crate::error::CoreError;

const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(20);
/// Default subscription `User-Agent`, overridable per profile.
///
/// Airport panels (V2Board/Xboard/SSPanel and friends) select the response format by matching
/// UA substrings such as `clash-verge`, `clash.meta` or `mihomo`, and some parse the version
/// following the first `/v` to gate newer protocols (VLESS Reality, Hysteria2, TUIC, ...).
/// The Clash Verge Rev-compatible token (`clash-verge/v2.4.3`, CVR's own default format) comes
/// first for maximum compatibility, followed by `mihomo` and the real client identity.
pub const DEFAULT_SUBSCRIPTION_USER_AGENT: &str = concat!(
    "clash-verge/v",
    "2.4.3",
    " mihomo Verve/",
    env!("CARGO_PKG_VERSION")
);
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

/// Network route used to download a remote subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchRoute {
    /// Direct connection that ignores every proxy (including environment variables).
    Direct,
    /// Through the running Mihomo kernel's local mixed port.
    KernelProxy,
    /// Through the proxy currently configured in the operating system.
    SystemProxy,
}

impl FetchRoute {
    /// Fallback order tried after the remembered and preferred routes.
    pub const FALLBACK: [Self; 3] = [Self::Direct, Self::KernelProxy, Self::SystemProxy];

    /// Stable lowercase label used in logs and aggregated error messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::KernelProxy => "kernel proxy",
            Self::SystemProxy => "system proxy",
        }
    }
}

impl std::fmt::Display for FetchRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Proxy `Basic` credentials taken from the first `authentication` entry of the running config.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyCredentials {
    /// Proxy user name.
    pub username: String,
    /// Proxy password.
    pub password: String,
}

impl std::fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl ProxyCredentials {
    /// Parses the first `user:password` entry of a Mihomo `authentication` list from `yaml`.
    ///
    /// Returns `None` when the document has no usable `authentication` entry. The document is only
    /// parsed when it mentions `authentication`, so large runtime configs stay cheap to inspect.
    pub fn from_config_yaml(yaml: &str) -> Option<Self> {
        if !yaml.contains("authentication") {
            return None;
        }
        let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml).ok()?;
        doc.get("authentication")?
            .as_sequence()?
            .iter()
            .filter_map(serde_yaml_ng::Value::as_str)
            .find_map(|entry| {
                let (user, pass) = entry.split_once(':')?;
                (!user.is_empty()).then(|| Self {
                    username: user.to_owned(),
                    password: pass.to_owned(),
                })
            })
    }
}

/// HTTP request options applied when downloading a remote subscription profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOptions {
    /// Whether to route the request through the local Verve proxy (`http://127.0.0.1:{proxy_port}`).
    pub use_proxy: bool,
    /// Local HTTP/mixed proxy port used when `use_proxy` is `true`.
    pub proxy_port: u16,
    /// Proxy credentials sent to the local Verve proxy when `use_proxy` is `true`.
    pub proxy_auth: Option<ProxyCredentials>,
    /// OS proxy URL (`http://host:port`) used when `use_proxy` is `false`; `None` connects directly.
    pub system_proxy: Option<String>,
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
            proxy_auth: None,
            system_proxy: None,
            user_agent: None,
            timeout: SUBSCRIPTION_TIMEOUT,
        }
    }
}

impl FetchOptions {
    /// Route these options select: kernel proxy, OS proxy, or a direct connection.
    pub fn route(&self) -> FetchRoute {
        if self.use_proxy {
            FetchRoute::KernelProxy
        } else if self.system_proxy.is_some() {
            FetchRoute::SystemProxy
        } else {
            FetchRoute::Direct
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
                .user_agent(DEFAULT_SUBSCRIPTION_USER_AGENT)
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

        if options.route() == FetchRoute::Direct
            && custom_ua.is_none()
            && options.timeout == SUBSCRIPTION_TIMEOUT
        {
            return Ok(self.default_client().clone());
        }

        let mut builder = reqwest::Client::builder()
            .timeout(options.timeout)
            .user_agent(custom_ua.unwrap_or(DEFAULT_SUBSCRIPTION_USER_AGENT))
            .no_proxy();

        if options.use_proxy {
            let proxy_url = format!("http://127.0.0.1:{}", options.proxy_port);
            let mut proxy = reqwest::Proxy::all(&proxy_url).map_err(|err| {
                CoreError::Subscription(format!("invalid local proxy `{proxy_url}`: {err}"))
            })?;
            if let Some(auth) = &options.proxy_auth {
                proxy = proxy.basic_auth(&auth.username, &auth.password);
            }
            builder = builder.proxy(proxy);
        } else if let Some(proxy_url) = options.system_proxy.as_deref() {
            let proxy = reqwest::Proxy::all(proxy_url)
                .map_err(|err| CoreError::Subscription(format!("invalid system proxy: {err}")))?;
            builder = builder.proxy(proxy);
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
            let response = client.get(trimmed).send().await.map_err(|err| {
                CoreError::Subscription(format!("HTTP request failed: {}", err.without_url()))
            })?;

            let status = response.status();
            if !status.is_success() {
                return Err(CoreError::Subscription(format!(
                    "subscription server returned HTTP {status}"
                )));
            }

            let headers = response.headers();
            let userinfo_header = header_to_string(headers, "subscription-userinfo")
                .or_else(|| header_to_string(headers, "x-oss-meta-subscription-userinfo"));
            let profile_title = header_to_string(headers, "profile-title");
            let content_disposition = header_to_string(headers, "content-disposition");
            let update_interval_mins = header_to_string(headers, "profile-update-interval")
                .as_deref()
                .and_then(parse_profile_update_interval_mins);
            let web_page_url = header_to_string(headers, "profile-web-page-url")
                .as_deref()
                .and_then(parse_profile_web_page_url);

            let usage = userinfo_header
                .as_deref()
                .and_then(parse_subscription_userinfo);
            let suggested_name = infer_profile_name(
                trimmed,
                profile_title.as_deref(),
                content_disposition.as_deref(),
            );

            let bytes = read_response_bytes_capped(response, MAX_SUBSCRIPTION_BODY_BYTES)
                .await
                .map_err(CoreError::Subscription)?;
            let mut raw_yaml = String::from_utf8(bytes).map_err(|err| {
                CoreError::Subscription(format!("subscription response is not valid UTF-8: {err}"))
            })?;
            if raw_yaml.starts_with('\u{feff}') {
                raw_yaml.drain(..'\u{feff}'.len_utf8());
            }

            validate_remote_profile_yaml(&raw_yaml)?;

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
        .map_err(|err| format!("failed to read response body: {}", err.without_url()))?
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

/// Reads a header as trimmed text. Falls back to lossy UTF-8 decoding because many panels send
/// raw (non-RFC 8187) UTF-8 in `profile-title` / `content-disposition`, which
/// [`reqwest::header::HeaderValue::to_str`] rejects as non-visible-ASCII.
fn header_to_string(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?;
    let text = match value.to_str() {
        Ok(ascii) => ascii.to_owned(),
        Err(_) => String::from_utf8_lossy(value.as_bytes()).into_owned(),
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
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

    for part in header.split([';', ',']) {
        let Some((raw_key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let Some(parsed) = parse_userinfo_number(raw_val) else {
            continue;
        };
        match key.as_str() {
            "upload" => upload_bytes = parsed,
            "download" => download_bytes = parsed,
            "total" => total_bytes = (parsed > 0).then_some(parsed),
            "expire" => {
                expire_unix_secs = i64::try_from(parsed).ok().filter(|&secs| secs > 0);
            }
            _ => continue,
        }
        matched_any = true;
    }

    matched_any.then_some(SubscriptionUserInfo {
        upload_bytes,
        download_bytes,
        total_bytes,
        expire_unix_secs,
    })
}

/// Parses a non-negative `subscription-userinfo` quantity, tolerating the float / exponent
/// notation (`1.073741824E10`) some panels emit. Negative or non-finite values are rejected.
fn parse_userinfo_number(raw: &str) -> Option<u64> {
    let trimmed = raw.trim().trim_matches('"');
    if let Ok(int) = trimmed.parse::<u64>() {
        return Some(int);
    }
    let float = trimmed.parse::<f64>().ok()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (float.is_finite() && float >= 0.0).then_some(float as u64)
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
            // RFC 5987 ext-value: `charset'[language]'pct-encoded`.
            let unquoted = val.trim_matches('"');
            let encoded = unquoted.splitn(3, '\'').nth(2).unwrap_or(unquoted);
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
    for suffix in [".yaml", ".yml"] {
        if let Some(prefix_len) = trimmed.len().checked_sub(suffix.len())
            && trimmed.as_bytes()[prefix_len..].eq_ignore_ascii_case(suffix.as_bytes())
        {
            return trimmed[..prefix_len].trim();
        }
    }
    trimmed
}

/// Validates that `raw_yaml` is non-empty and parses as a YAML mapping document.
///
/// Bodies that are recognisably not a Clash/Mihomo profile (V2Ray-style share-link lists,
/// base64-encoded share-link lists, HTML pages) yield an actionable error instead of a raw YAML
/// parser message.
pub fn validate_profile_yaml(raw_yaml: &str) -> Result<(), CoreError> {
    parse_profile_mapping(raw_yaml).map(|_| ())
}

/// Validates a downloaded remote subscription like [`validate_profile_yaml`] and additionally
/// requires a `proxies` or `proxy-providers` section, matching Clash Verge Rev's import check.
pub fn validate_remote_profile_yaml(raw_yaml: &str) -> Result<(), CoreError> {
    let mapping = parse_profile_mapping(raw_yaml)?;
    let has_section = |key: &str| mapping.contains_key(serde_yaml_ng::Value::from(key));
    if !has_section("proxies") && !has_section("proxy-providers") {
        return Err(CoreError::Subscription(
            "subscription profile contains neither `proxies` nor `proxy-providers`; the URL may \
             not be a Clash/Mihomo subscription"
                .into(),
        ));
    }
    Ok(())
}

fn parse_profile_mapping(raw_yaml: &str) -> Result<serde_yaml_ng::Mapping, CoreError> {
    if raw_yaml.trim().is_empty() {
        return Err(CoreError::Subscription(
            "subscription response body is empty".into(),
        ));
    }

    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw_yaml) {
        Ok(serde_yaml_ng::Value::Mapping(mapping)) => Ok(mapping),
        other => {
            if let Some(kind) = detect_non_profile_body(raw_yaml) {
                return Err(CoreError::Subscription(kind.message().into()));
            }
            Err(CoreError::Subscription(match other {
                Err(err) => format!("invalid YAML subscription document: {err}"),
                Ok(_) => "subscription YAML root must be a mapping".into(),
            }))
        }
    }
}

/// Recognised response bodies that are not Clash/Mihomo YAML profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonProfileBody {
    /// Plain-text list of V2Ray-style share links (`ss://`, `vmess://`, `trojan://`, ...).
    ShareLinks,
    /// Base64-encoded list of share links (the common V2RayN subscription format).
    Base64ShareLinks,
    /// HTML page (panel login page, CDN challenge, error page).
    Html,
}

impl NonProfileBody {
    fn message(self) -> &'static str {
        match self {
            Self::ShareLinks | Self::Base64ShareLinks => {
                "subscription returned a V2Ray-style share-link list (ss://, vmess://, trojan://, \
                 vless://, ...) instead of a Clash/Mihomo YAML profile; use your provider's \
                 Clash/Mihomo subscription link (often a `clash` option or a `&flag=clash` \
                 parameter) or convert it with a subscription converter"
            }
            Self::Html => {
                "subscription returned an HTML page instead of a Clash/Mihomo YAML profile; the \
                 link may be expired, require login, or be blocked by a CDN challenge"
            }
        }
    }
}

const SHARE_LINK_SCHEMES: &[&str] = &[
    "ss://",
    "ssr://",
    "vmess://",
    "vless://",
    "trojan://",
    "hysteria://",
    "hysteria2://",
    "hy2://",
    "tuic://",
    "wireguard://",
    "wg://",
    "anytls://",
    "socks://",
    "socks5://",
    "snell://",
    "juicity://",
    "mieru://",
];

/// Classifies a non-YAML subscription body so callers can return an actionable error.
pub fn detect_non_profile_body(body: &str) -> Option<NonProfileBody> {
    let trimmed = body.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return None;
    }

    let head: String = trimmed
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") {
        return Some(NonProfileBody::Html);
    }

    if contains_share_links(trimmed) {
        return Some(NonProfileBody::ShareLinks);
    }

    let looks_base64 = trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'+' | b'/' | b'-' | b'_' | b'=')
            || b.is_ascii_whitespace()
    });
    if looks_base64
        && let Some(decoded) = decode_base64_utf8(trimmed)
        && contains_share_links(&decoded)
    {
        return Some(NonProfileBody::Base64ShareLinks);
    }

    None
}

fn contains_share_links(text: &str) -> bool {
    text.lines().any(|line| {
        let prefix: String = line
            .trim()
            .chars()
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        SHARE_LINK_SCHEMES
            .iter()
            .any(|scheme| prefix.starts_with(scheme))
    })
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
    fn default_user_agent_is_cvr_and_mihomo_compatible() {
        assert!(DEFAULT_SUBSCRIPTION_USER_AGENT.starts_with("clash-verge/v"));
        assert!(DEFAULT_SUBSCRIPTION_USER_AGENT.contains("mihomo"));
        assert!(
            DEFAULT_SUBSCRIPTION_USER_AGENT.contains(concat!("Verve/", env!("CARGO_PKG_VERSION")))
        );
    }

    #[test]
    fn parses_userinfo_float_and_comma_separated_variants() {
        let parsed = parse_subscription_userinfo(
            "upload=1.5E3, download=2048; total=1.073741824E10; expire=",
        )
        .expect("float notation must parse");
        assert_eq!(parsed.upload_bytes, 1500);
        assert_eq!(parsed.download_bytes, 2048);
        assert_eq!(parsed.total_bytes, Some(10_737_418_240));
        assert_eq!(parsed.expire_unix_secs, None);
        assert_eq!(parse_subscription_userinfo("upload=-1"), None);
    }

    #[test]
    fn parses_rfc5987_content_disposition_with_language_tag() {
        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                None,
                Some(
                    "attachment; filename=fallback.yaml; filename*=UTF-8'zh'%E6%9C%BA%E5%9C%BA.yaml"
                )
            ),
            Some("机场".into())
        );
    }

    #[test]
    fn infers_non_ascii_profile_names_without_yaml_extension_without_panicking() {
        assert_eq!(strip_yaml_extension("机场"), "机场");
        assert_eq!(strip_yaml_extension("我的机场节点"), "我的机场节点");
        assert_eq!(strip_yaml_extension("中.yml"), "中");
        assert_eq!(strip_yaml_extension("节点🚀.YAML"), "节点🚀");
        assert_eq!(strip_yaml_extension("节点🚀"), "节点🚀");
        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                None,
                Some("attachment; filename*=UTF-8''%E6%9C%BA%E5%9C%BA")
            ),
            Some("机场".into())
        );
        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/get",
                None,
                Some("attachment; filename=\"我的机场\"")
            ),
            Some("我的机场".into())
        );
        assert_eq!(
            infer_profile_name(
                "https://sub.example.com/sub/%E6%9C%BA%E5%9C%BA%E8%AE%A2%E9%98%85?token=abc",
                None,
                None
            ),
            Some("机场订阅".into())
        );
    }

    #[test]
    fn detects_share_link_base64_and_html_bodies_with_actionable_errors() {
        let links = "ss://YWVzLTI1Ni1nY206cGFzcw@1.2.3.4:8388#node\nvmess://eyJ2IjoiMiJ9\n";
        assert_eq!(
            detect_non_profile_body(links),
            Some(NonProfileBody::ShareLinks)
        );
        let err = validate_profile_yaml(links).expect_err("share links are not a profile");
        assert!(err.to_string().contains("share-link list"), "{err}");

        // base64("trojan://pw@example.com:443#a\nhysteria2://pw@example.com:443#b")
        let b64 =
            "dHJvamFuOi8vcHdAZXhhbXBsZS5jb206NDQzI2EKaHlzdGVyaWEyOi8vcHdAZXhhbXBsZS5jb206NDQzI2I=";
        assert_eq!(
            detect_non_profile_body(b64),
            Some(NonProfileBody::Base64ShareLinks)
        );
        let err = validate_profile_yaml(b64).expect_err("base64 share links are not a profile");
        assert!(err.to_string().contains("share-link list"), "{err}");

        let html = "<!DOCTYPE html><html><body>login</body></html>";
        assert_eq!(detect_non_profile_body(html), Some(NonProfileBody::Html));
        assert!(
            validate_profile_yaml(html)
                .expect_err("html is not a profile")
                .to_string()
                .contains("HTML page")
        );

        assert_eq!(detect_non_profile_body("- just\n- a\n- sequence\n"), None);
    }

    #[test]
    fn remote_profile_requires_proxies_or_providers() {
        assert!(validate_remote_profile_yaml("proxies: []\n").is_ok());
        assert!(validate_remote_profile_yaml("proxy-providers:\n  p:\n    type: http\n").is_ok());
        let err = validate_remote_profile_yaml("mixed-port: 7890\nrules: []\n")
            .expect_err("profile without proxies must be rejected");
        assert!(err.to_string().contains("proxy-providers"), "{err}");
    }

    /// Serves exactly one raw HTTP/1.1 response on an ephemeral loopback port.
    async fn serve_once(
        head: Vec<u8>,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.expect("read request");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let mut resp = b"HTTP/1.1 200 OK\r\n".to_vec();
            resp.extend_from_slice(&head);
            resp.extend_from_slice(
                format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            resp.extend_from_slice(body.as_bytes());
            sock.write_all(&resp).await.expect("write response");
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&req).into_owned()
        });
        (
            format!("http://{addr}/api/v1/client/subscribe?token=x"),
            task,
        )
    }

    #[tokio::test]
    async fn reqwest_fetcher_parses_raw_utf8_headers_bom_and_sends_default_ua() {
        let mut head = Vec::new();
        head.extend_from_slice("profile-title: 机场 Sub\r\n".as_bytes());
        head.extend_from_slice(
            b"subscription-userinfo: upload=1; download=2; total=3; expire=4\r\n",
        );
        head.extend_from_slice(b"profile-update-interval: 12\r\n");
        head.extend_from_slice(b"profile-web-page-url: https://panel.example/user\r\n");
        let (url, server) = serve_once(head, "\u{feff}proxies: []\nrules: []\n").await;

        let details = ReqwestSubscriptionFetcher::new()
            .fetch_detailed_with_options(&url, &FetchOptions::default())
            .await
            .expect("fetch succeeds");
        let request = server.await.expect("server task");

        assert!(
            request.to_ascii_lowercase().contains(&format!(
                "user-agent: {}",
                DEFAULT_SUBSCRIPTION_USER_AGENT.to_ascii_lowercase()
            )),
            "default UA must be sent: {request}"
        );
        assert_eq!(
            details.subscription.suggested_name.as_deref(),
            Some("机场 Sub")
        );
        assert!(details.subscription.raw_yaml.starts_with("proxies:"));
        assert_eq!(
            details.subscription.usage.as_ref().map(|u| u.total_bytes),
            Some(Some(3))
        );
        assert_eq!(details.update_interval_mins, Some(720));
        assert_eq!(
            details.web_page_url.as_deref(),
            Some("https://panel.example/user")
        );
    }

    #[tokio::test]
    async fn reqwest_fetcher_handles_non_ascii_content_disposition_without_yaml_extension() {
        let head =
            b"content-disposition: attachment; filename*=UTF-8''%E6%9C%BA%E5%9C%BA\r\n".to_vec();
        let (url, server) = serve_once(head, "proxies: []\nrules: []\n").await;

        let details = ReqwestSubscriptionFetcher::new()
            .fetch_detailed_with_options(&url, &FetchOptions::default())
            .await
            .expect("non-ASCII filename without .yaml extension must succeed");
        let _ = server.await;
        assert_eq!(details.subscription.suggested_name.as_deref(), Some("机场"));
    }

    #[tokio::test]
    async fn reqwest_fetcher_rejects_share_link_bodies_with_actionable_error() {
        let (url, server) = serve_once(
            Vec::new(),
            "vless://uuid@example.com:443?security=reality#n\n",
        )
        .await;
        let err = ReqwestSubscriptionFetcher::new()
            .fetch_detailed_with_options(&url, &FetchOptions::default())
            .await
            .expect_err("share links are not a Clash profile");
        let _ = server.await;
        assert!(err.to_string().contains("share-link list"), "{err}");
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
