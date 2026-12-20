//! Remote subscription fetching, response header parsing, deep-link parsing, and YAML validation.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};

pub use crate::direct_bypass::{DirectBypass, DirectDnsLookup};
use crate::error::CoreError;
use crate::http::format_reqwest_error;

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
    /// `true` when the server replied `304 Not Modified` (body is empty and existing YAML stays intact).
    pub not_modified: bool,
    /// Optional `ETag` validator extracted from the final `200`/`304` HTTP response.
    pub etag: Option<String>,
    /// Optional `Last-Modified` validator extracted from the final `200`/`304` HTTP response.
    pub last_modified: Option<String>,
    /// Number of HTTP `3xx` redirect hops followed before reaching the final response.
    pub redirect_hops: u8,
}

impl From<FetchedSubscription> for FetchedSubscriptionDetails {
    fn from(subscription: FetchedSubscription) -> Self {
        Self {
            subscription,
            update_interval_mins: None,
            web_page_url: None,
            not_modified: false,
            etag: None,
            last_modified: None,
            redirect_hops: 0,
        }
    }
}

/// Outcome of a single network route attempt while fetching a remote subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRouteAttempt {
    /// Network route tried for this attempt.
    pub route: FetchRoute,
    /// Elapsed time of this attempt in milliseconds.
    pub duration_ms: u64,
    /// Whether this attempt succeeded (`200` or `304`).
    pub succeeded: bool,
    /// URL-sanitized error summary when `succeeded` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Sanitized in-memory diagnostics captured for the most recent fetch of a remote profile.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FetchDiagnostics {
    /// Final route that succeeded, or `None` when every attempted route failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_route: Option<FetchRoute>,
    /// Total elapsed time across all attempted routes in milliseconds.
    pub total_duration_ms: u64,
    /// `true` when the server replied `304 Not Modified`.
    #[serde(default)]
    pub not_modified: bool,
    /// Number of HTTP `3xx` redirects followed on the final attempt.
    #[serde(default)]
    pub redirect_hops: u8,
    /// Unix timestamp (seconds) when this fetch completed.
    pub fetched_at_unix_secs: i64,
    /// Ordered list of attempted routes and their sanitized outcomes.
    #[serde(default)]
    pub attempts: Vec<FetchRouteAttempt>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    /// Optional physical-interface + real-IP DNS bypass applied to [`FetchRoute::Direct`] while TUN is active.
    pub direct_bypass: Option<DirectBypass>,
    /// Optional custom `User-Agent` header overriding the default Verve agent string.
    pub user_agent: Option<String>,
    /// Maximum HTTP request duration before timing out.
    pub timeout: Duration,
    /// Whether to accept invalid or self-signed TLS certificates for this profile.
    pub accept_invalid_certs: bool,
    /// Optional cached `ETag` sent as `If-None-Match` for conditional `304 Not Modified` checks.
    pub if_none_match: Option<String>,
    /// Optional cached `Last-Modified` value sent as `If-Modified-Since` for conditional checks.
    pub if_modified_since: Option<String>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            use_proxy: false,
            proxy_port: 7897,
            proxy_auth: None,
            system_proxy: None,
            direct_bypass: None,
            user_agent: None,
            timeout: SUBSCRIPTION_TIMEOUT,
            accept_invalid_certs: false,
            if_none_match: None,
            if_modified_since: None,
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

    fn default_client(&self) -> Result<&reqwest::Client, CoreError> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let built = reqwest::Client::builder()
            .timeout(SUBSCRIPTION_TIMEOUT)
            .user_agent(DEFAULT_SUBSCRIPTION_USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|err| {
                CoreError::Subscription(format!("failed to build direct HTTP client: {err}"))
            })?;
        Ok(self.client.get_or_init(|| built))
    }

    fn build_client(
        &self,
        url: &str,
        options: &FetchOptions,
    ) -> Result<reqwest::Client, CoreError> {
        let custom_ua = options
            .user_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let direct_bypass = (options.route() == FetchRoute::Direct)
            .then_some(options.direct_bypass.as_ref())
            .flatten()
            .filter(|bypass| bypass.applies_to_url(url));

        if options.route() == FetchRoute::Direct
            && custom_ua.is_none()
            && options.timeout == SUBSCRIPTION_TIMEOUT
            && !options.accept_invalid_certs
            && direct_bypass.is_none()
        {
            return Ok(self.default_client()?.clone());
        }

        let mut builder = reqwest::Client::builder()
            .timeout(options.timeout)
            .user_agent(custom_ua.unwrap_or(DEFAULT_SUBSCRIPTION_USER_AGENT))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();

        if options.accept_invalid_certs {
            builder = builder.danger_accept_invalid_certs(true);
        }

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
        } else if let Some(bypass) = direct_bypass {
            builder = bypass.apply_to_client_builder(builder, Some(options.timeout));
        }

        builder
            .build()
            .map_err(|err| CoreError::Subscription(format!("failed to build HTTP client: {err}")))
    }

    async fn send_get_hop(
        &self,
        url: &str,
        options: &FetchOptions,
    ) -> Result<reqwest::Response, CoreError> {
        let client = self.build_client(url, options)?;
        let apply_conditional_headers = |mut req: reqwest::RequestBuilder| {
            if let Some(etag) = options
                .if_none_match
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            if let Some(modified_since) = options
                .if_modified_since
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                req = req.header(reqwest::header::IF_MODIFIED_SINCE, modified_since);
            }
            req
        };
        match apply_conditional_headers(client.get(url)).send().await {
            Ok(resp) => Ok(resp),
            Err(primary_err) => {
                let fallback_bypass = (options.route() == FetchRoute::Direct)
                    .then_some(options.direct_bypass.as_ref())
                    .flatten()
                    .and_then(|bypass| bypass.fallback_for_url(url));
                if let Some(alt_bypass) = fallback_bypass {
                    let alt_options = FetchOptions {
                        direct_bypass: Some(alt_bypass),
                        ..options.clone()
                    };
                    if let Ok(alt_client) = self.build_client(url, &alt_options)
                        && let Ok(resp) =
                            apply_conditional_headers(alt_client.get(url)).send().await
                    {
                        return Ok(resp);
                    }
                }
                Err(CoreError::Subscription(format!(
                    "HTTP request failed: {}",
                    format_reqwest_error(primary_err)
                )))
            }
        }
    }
}

const MAX_REDIRECT_HOPS: usize = 10;

/// Returns `true` when `err` represents a deterministic non-network failure (invalid URL, HTTP
/// 4xx client error other than 407 Proxy Auth, oversized response, redirect loop, or non-YAML
/// body) that should short-circuit route fallback instead of retrying across other proxies.
pub(crate) fn is_non_network_subscription_error(err: &CoreError) -> bool {
    match err {
        CoreError::InvalidInput(_) => true,
        CoreError::Subscription(msg) => {
            if let Some(rest) = msg.strip_prefix("subscription server returned HTTP ") {
                let code = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u16>().ok());
                if let Some(code) = code {
                    return (400..500).contains(&code) && code != 407;
                }
            }
            msg.contains("exceeds limit of")
                || msg.contains("exceeded maximum allowed size")
                || msg.contains("too many redirects")
                || msg.contains("redirect target must start with http://")
                || msg.contains("share-link list")
                || msg.contains("HTML page")
                || msg.contains("invalid YAML subscription document")
                || msg.contains("subscription YAML root must be a mapping")
                || msg.contains("subscription response body is empty")
                || msg.contains("neither `proxies` nor `proxy-providers`")
                || msg.contains("not valid UTF-8")
        }
        _ => false,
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

            let mut current_url = trimmed.to_owned();
            let mut userinfo_header: Option<String> = None;
            let mut profile_title: Option<String> = None;
            let mut content_disposition: Option<String> = None;
            let mut update_interval_mins: Option<u32> = None;
            let mut web_page_url: Option<String> = None;

            let (response, redirect_hops) = {
                let mut hops = 0usize;
                loop {
                    let resp = self.send_get_hop(&current_url, options).await?;

                    let headers = resp.headers();
                    if let Some(h) = header_to_string(headers, "subscription-userinfo")
                        .or_else(|| header_to_string(headers, "x-oss-meta-subscription-userinfo"))
                    {
                        userinfo_header = Some(h);
                    }
                    if profile_title.is_none()
                        && let Some(h) = header_to_string(headers, "profile-title")
                        && decode_profile_title(&h).is_some()
                    {
                        profile_title = Some(h);
                    }
                    if content_disposition.is_none()
                        && let Some(h) = header_to_string(headers, "content-disposition")
                        && parse_content_disposition_filename(&h)
                            .is_some_and(|f| !strip_yaml_extension(&f).is_empty())
                    {
                        content_disposition = Some(h);
                    }
                    if let Some(mins) = header_to_string(headers, "profile-update-interval")
                        .as_deref()
                        .and_then(parse_profile_update_interval_mins)
                    {
                        update_interval_mins = Some(mins);
                    }
                    if let Some(page) = header_to_string(headers, "profile-web-page-url")
                        .as_deref()
                        .and_then(parse_profile_web_page_url)
                    {
                        web_page_url = Some(page);
                    }

                    let status = resp.status();
                    if matches!(
                        status,
                        reqwest::StatusCode::MOVED_PERMANENTLY
                            | reqwest::StatusCode::FOUND
                            | reqwest::StatusCode::SEE_OTHER
                            | reqwest::StatusCode::TEMPORARY_REDIRECT
                            | reqwest::StatusCode::PERMANENT_REDIRECT
                    ) {
                        let Some(location) = header_to_string(headers, "location") else {
                            return Err(CoreError::Subscription(format!(
                                "subscription server returned HTTP {status} without Location header"
                            )));
                        };
                        hops += 1;
                        if hops > MAX_REDIRECT_HOPS {
                            return Err(CoreError::Subscription(format!(
                                "subscription exceeded too many redirects (> {MAX_REDIRECT_HOPS})"
                            )));
                        }
                        let base = reqwest::Url::parse(&current_url).map_err(|err| {
                            CoreError::Subscription(format!("invalid redirect base URL: {err}"))
                        })?;
                        let next = base.join(&location).map_err(|err| {
                            CoreError::Subscription(format!("invalid redirect target URL: {err}"))
                        })?;
                        let next_str = next.as_str();
                        if !is_supported_http_url(next_str) {
                            return Err(CoreError::Subscription(
                                "redirect target must start with http:// or https://".into(),
                            ));
                        }
                        current_url = next_str.to_owned();
                        continue;
                    }

                    break (resp, u8::try_from(hops).unwrap_or(u8::MAX));
                }
            };

            let usage = userinfo_header
                .as_deref()
                .and_then(parse_subscription_userinfo);
            let suggested_name = infer_profile_name_with_redirect_fallback(
                trimmed,
                &current_url,
                profile_title.as_deref(),
                content_disposition.as_deref(),
            );
            let etag = header_to_string(response.headers(), "etag")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            let last_modified = header_to_string(response.headers(), "last-modified")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());

            let status = response.status();
            if status == reqwest::StatusCode::NOT_MODIFIED {
                return Ok(FetchedSubscriptionDetails {
                    subscription: FetchedSubscription {
                        raw_yaml: String::new(),
                        suggested_name,
                        usage,
                    },
                    update_interval_mins,
                    web_page_url,
                    not_modified: true,
                    etag,
                    last_modified,
                    redirect_hops,
                });
            }
            if !status.is_success() {
                return Err(CoreError::Subscription(format!(
                    "subscription server returned HTTP {status}"
                )));
            }

            let content_type = header_to_string(response.headers(), "content-type");
            let bytes = read_response_bytes_capped(response, MAX_SUBSCRIPTION_BODY_BYTES)
                .await
                .map_err(CoreError::Subscription)?;
            let mut raw_yaml = decode_subscription_bytes(&bytes, content_type.as_deref())?;
            if raw_yaml.starts_with('\u{feff}') {
                raw_yaml.drain(..'\u{feff}'.len_utf8());
            }

            if let Some(decoded_yaml) = try_decode_base64_clash_yaml(&raw_yaml) {
                raw_yaml = decoded_yaml;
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
                not_modified: false,
                etag,
                last_modified,
                redirect_hops,
            })
        })
    }
}

/// Decodes raw subscription response bytes into a Rust `String`, handling UTF-8 (with optional
/// BOM), UTF-16LE/BE (BOM or `charset=`), ISO-8859-1 / Windows-1252, and GBK/GB18030 (using
/// native Windows `MultiByteToWideChar` when available, with a graceful lossy fallback on other
/// platforms for non-binary text).
fn decode_subscription_bytes(
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<String, CoreError> {
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF])
        && let Ok(text) = std::str::from_utf8(stripped)
    {
        return Ok(text.to_owned());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Ok(decode_utf16_le(rest));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Ok(decode_utf16_be(rest));
    }

    let charset = content_type.and_then(extract_charset_param);
    if let Some(cs) = charset.as_deref() {
        let lower = cs.to_ascii_lowercase();
        if lower == "utf-16le" || lower == "utf16le" {
            return Ok(decode_utf16_le(bytes));
        }
        if lower == "utf-16be" || lower == "utf16be" {
            return Ok(decode_utf16_be(bytes));
        }
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_owned());
    }

    if let Some(cs) = charset.as_deref() {
        let lower = cs.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "iso-8859-1" | "latin1" | "latin-1" | "windows-1252" | "cp1252"
        ) {
            return Ok(bytes.iter().map(|&b| char::from(b)).collect());
        }
        #[cfg(windows)]
        if matches!(
            lower.as_str(),
            "gbk" | "gb2312" | "gb18030" | "cp936" | "x-gbk"
        ) {
            let code_page = if lower == "gb18030" { 54936 } else { 936 };
            if let Some(decoded) = decode_windows_codepage(bytes, code_page) {
                return Ok(decoded);
            }
        }
    }

    // Reject binary payloads containing NUL bytes; otherwise try Windows GBK/GB18030 auto-decode
    // before falling back to lossy UTF-8 so YAML with a stray GBK comment/node name still loads.
    if bytes.contains(&0) {
        return Err(CoreError::Subscription(
            "subscription response is not valid UTF-8".into(),
        ));
    }

    #[cfg(windows)]
    if let Some(decoded) =
        decode_windows_codepage(bytes, 54936).or_else(|| decode_windows_codepage(bytes, 936))
    {
        return Ok(decoded);
    }

    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn extract_charset_param(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("charset") {
            let cleaned = val.trim().trim_matches('"').trim_matches('\'');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_be_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(windows)]
fn decode_windows_codepage(bytes: &[u8], code_page: u32) -> Option<String> {
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }

    let len = i32::try_from(bytes.len()).ok()?;
    if len == 0 {
        return Some(String::new());
    }
    // SAFETY: `bytes` is valid for `len` bytes; passing null output queries the needed UTF-16 length.
    let needed = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` has capacity `needed` u16 elements for the conversion output.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    String::from_utf16(&wide).ok()
}

/// Decodes a Base64-wrapped Clash/Mihomo YAML body into raw YAML text when the raw payload is not
/// already a YAML mapping and decodes to a valid mapping containing `proxies` or `proxy-providers`.
pub(crate) fn try_decode_base64_clash_yaml(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if matches!(
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(trimmed),
        Ok(serde_yaml_ng::Value::Mapping(_))
    ) {
        return None;
    }
    let looks_base64 = trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'+' | b'/' | b'-' | b'_' | b'=')
            || b.is_ascii_whitespace()
    });
    if !looks_base64 {
        return None;
    }
    let decoded = decode_base64_utf8(trimmed)?;
    let decoded_clean = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    validate_remote_profile_yaml(decoded_clean).ok()?;
    Some(decoded_clean.to_owned())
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

    while let Some(chunk) = response.chunk().await.map_err(|err| {
        format!(
            "failed to read response body: {}",
            format_reqwest_error(err)
        )
    })? {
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

/// Parses a `clash://`, `clash-verge://`, `mihomo://`, `clashmeta://`, or `verve://`
/// `install-config?url=...&name=...` deep-link URL into a validated [`DeepLinkImportRequest`].
pub fn parse_deep_link_import_url(raw: &str) -> Result<DeepLinkImportRequest, CoreError> {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(CoreError::InvalidInput(
            "deep-link URL must include a scheme (`clash://`, `clash-verge://`, `mihomo://`, `clashmeta://`, or `verve://`)"
                .into(),
        ));
    };

    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "clash" | "clash-verge" | "mihomo" | "clashmeta" | "verve"
    ) {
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
    let mut subscription_url_raw: Option<String> = None;
    let mut name_raw: Option<String> = None;
    let mut collecting_url = false;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let split = pair.split_once('=');
        let key_opt = split.map(|(k, _)| decode_query_component(k));
        if let Some(ref key) = key_opt {
            if key.eq_ignore_ascii_case("url") {
                let raw_val = split.map_or("", |(_, v)| v);
                subscription_url_raw = Some(raw_val.to_owned());
                collecting_url = true;
                continue;
            }
            if key.eq_ignore_ascii_case("name") {
                let raw_val = split.map_or("", |(_, v)| v);
                name_raw = Some(raw_val.to_owned());
                collecting_url = false;
                continue;
            }
        }
        // Preserve unencoded `&foo=bar` query parameters belonging to an unencoded `url=https://...`.
        if collecting_url && let Some(ref mut current) = subscription_url_raw {
            current.push('&');
            current.push_str(pair);
        }
    }

    let url_decoded = subscription_url_raw
        .as_deref()
        .map(decode_deep_link_url_param)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::InvalidInput("deep-link URL is missing required `url` parameter".into())
        })?;
    if !is_supported_http_url(&url_decoded) {
        return Err(CoreError::InvalidInput(
            "deep-link `url` parameter must start with http:// or https://".into(),
        ));
    }

    let name = name_raw
        .as_deref()
        .map(decode_query_component)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    Ok(DeepLinkImportRequest {
        url: url_decoded,
        name,
    })
}

fn decode_deep_link_url_param(raw: &str) -> String {
    let trimmed = raw.trim();
    // If the inner URL already starts with an unencoded `http://` or `https://`, preserve it
    // verbatim (keeping literal `+` signs and any inner `%XX` tokens intact).
    if is_supported_http_url(trimmed) {
        return trimmed.to_owned();
    }
    // Otherwise percent-decode WITHOUT replacing `+` with space, because `+` is common in tokens.
    percent_decode_str(trimmed).decode_utf8_lossy().into_owned()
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
    const MAX_SQLITE_U64: u64 = i64::MAX as u64;
    const MILLIS_THRESHOLD: u64 = 1_000_000_000_000;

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
            "upload" => upload_bytes = parsed.min(MAX_SQLITE_U64),
            "download" => download_bytes = parsed.min(MAX_SQLITE_U64),
            "total" => {
                total_bytes = (parsed > 0 && parsed <= MAX_SQLITE_U64).then_some(parsed);
            }
            "expire" => {
                let normalized = if parsed >= MILLIS_THRESHOLD {
                    parsed / 1000
                } else {
                    parsed
                };
                expire_unix_secs = i64::try_from(normalized).ok().filter(|&secs| secs > 0);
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
    if !float.is_finite() || float < 0.0 {
        return None;
    }
    if float >= u64::MAX as f64 {
        return Some(u64::MAX);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(float as u64)
}

/// Infers a human-readable profile name from `profile-title`, `content-disposition`, or `url`.
pub fn infer_profile_name(
    url: &str,
    profile_title: Option<&str>,
    content_disposition: Option<&str>,
) -> Option<String> {
    infer_profile_name_with_redirect_fallback(url, url, profile_title, content_disposition)
}

fn infer_profile_name_with_redirect_fallback(
    original_url: &str,
    final_url: &str,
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

    infer_name_from_url(original_url).or_else(|| {
        (final_url != original_url)
            .then(|| infer_name_from_url(final_url))
            .flatten()
    })
}

fn decode_profile_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Case-insensitive `base64:` prefix (e.g. `base64:`, `Base64:`, `BASE64:`).
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("base64:") {
        if let Some(decoded) = decode_base64_utf8(trimmed[7..].trim()) {
            let clean = decoded.trim();
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
        return None;
    }

    // RFC 2047 encoded words such as `=?UTF-8?B?...?=` or `=?UTF-8?Q?...?=`.
    if let Some(decoded) = decode_rfc2047_words(trimmed) {
        let clean = decoded.trim();
        if !clean.is_empty() {
            return Some(clean.to_owned());
        }
    }

    // Percent-encoded UTF-8 titles (e.g. `%E6%9C%BA%E5%9C%BA`).
    if has_percent_escape(trimmed) {
        let decoded = percent_decode_str(trimmed).decode_utf8_lossy();
        let clean = decoded.trim();
        if !clean.is_empty() {
            return Some(clean.to_owned());
        }
    }

    Some(trimmed.to_owned())
}

fn has_percent_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

fn decode_rfc2047_words(input: &str) -> Option<String> {
    if !input.contains("=?") || !input.contains("?=") {
        return None;
    }
    let mut out = String::new();
    let mut rest = input;
    let mut decoded_any = false;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        if !decoded_any || !before.trim().is_empty() {
            out.push_str(before);
        }
        let after_prefix = &rest[start + 2..];
        let Some(end) = after_prefix.find("?=") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let token = &after_prefix[..end];
        let mut parts = token.splitn(3, '?');
        let charset = parts.next().unwrap_or("");
        let encoding = parts.next().unwrap_or("");
        let payload = parts.next().unwrap_or("");
        let decoded_chunk = if charset.eq_ignore_ascii_case("utf-8")
            || charset.eq_ignore_ascii_case("utf8")
            || charset.eq_ignore_ascii_case("us-ascii")
        {
            if encoding.eq_ignore_ascii_case("B") {
                decode_base64_utf8(payload)
            } else if encoding.eq_ignore_ascii_case("Q") {
                decode_rfc2047_q(payload)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(text) = decoded_chunk {
            out.push_str(&text);
            decoded_any = true;
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_prefix[end + 2..];
    }
    out.push_str(rest);
    decoded_any.then_some(out)
}

fn decode_rfc2047_q(payload: &str) -> Option<String> {
    let bytes = payload.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
                let val = u8::from_str_radix(hex, 16).ok()?;
                out.push(val);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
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

    let after_at = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
    let host = if let Some(rest) = after_at.strip_prefix('[') {
        rest.split_once(']')
            .map_or(after_at, |(ipv6, _)| ipv6)
            .trim()
    } else {
        after_at.split(':').next().unwrap_or(after_at).trim()
    };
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
/// requires a non-null `proxies` sequence or `proxy-providers` mapping, matching Clash Verge Rev's
/// import check.
pub fn validate_remote_profile_yaml(raw_yaml: &str) -> Result<(), CoreError> {
    let mapping = parse_profile_mapping(raw_yaml)?;
    let has_proxies = matches!(
        mapping.get(serde_yaml_ng::Value::from("proxies")),
        Some(serde_yaml_ng::Value::Sequence(_))
    );
    let has_providers = matches!(
        mapping.get(serde_yaml_ng::Value::from("proxy-providers")),
        Some(serde_yaml_ng::Value::Mapping(_))
    );
    if !has_proxies && !has_providers {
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

    if matches!(
        detect_non_profile_body(raw_yaml),
        Some(NonProfileBody::Html)
    ) {
        return Err(CoreError::Subscription(
            NonProfileBody::Html.message().into(),
        ));
    }

    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw_yaml) {
        Ok(serde_yaml_ng::Value::Mapping(mapping)) => Ok(mapping),
        other => {
            if let Some(kind) = detect_non_profile_body(raw_yaml) {
                let message = match kind {
                    NonProfileBody::ShareLinks | NonProfileBody::Base64ShareLinks => {
                        let count = count_share_links(raw_yaml);
                        if count > 0 {
                            format!(
                                "subscription returned a V2Ray-style share-link list (detected \
                                 {count} node(s): ss://, vmess://, trojan://, vless://, ...) \
                                 instead of a Clash/Mihomo YAML profile; use your provider's \
                                 Clash/Mihomo subscription link (often a `clash` option or a \
                                 `&flag=clash` parameter) or convert it with a subscription \
                                 converter"
                            )
                        } else {
                            kind.message().to_owned()
                        }
                    }
                    NonProfileBody::Html => kind.message().to_owned(),
                };
                return Err(CoreError::Subscription(message));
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
    count_share_link_lines(text) > 0
}

fn count_share_link_lines(text: &str) -> usize {
    text.lines()
        .filter(|line| {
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
        .count()
}

/// Counts the number of V2Ray-style share-link entries detected in a plain-text or
/// Base64-encoded subscription response body.
#[must_use]
pub fn count_share_links(body: &str) -> usize {
    let trimmed = body.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return 0;
    }
    let direct = count_share_link_lines(trimmed);
    if direct > 0 {
        return direct;
    }
    let looks_base64 = trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'+' | b'/' | b'-' | b'_' | b'=')
            || b.is_ascii_whitespace()
    });
    if looks_base64 && let Some(decoded) = decode_base64_utf8(trimmed) {
        return count_share_link_lines(&decoded);
    }
    0
}

/// Returns `true` when `err` indicates the subscription server returned a V2Ray-style share-link
/// list instead of a Clash/Mihomo YAML profile.
#[must_use]
pub fn is_share_links_subscription_error(err: &CoreError) -> bool {
    matches!(err, CoreError::Subscription(msg) if msg.contains("share-link list"))
}

/// Appends `flag=clash` to an `http(s)://` subscription URL when it does not already carry a
/// `flag` or `target` query parameter (case-insensitive).
///
/// Returns `None` for non-HTTP(S) URLs, unparseable URLs, or URLs that already include a `flag`
/// or `target` query parameter. Existing query parameters and `#fragment` are preserved.
#[must_use]
pub fn append_clash_flag_param(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !is_supported_http_url(trimmed) {
        return None;
    }
    let mut parsed = reqwest::Url::parse(trimmed).ok()?;
    let has_format_param = parsed
        .query_pairs()
        .any(|(key, _)| key.eq_ignore_ascii_case("flag") || key.eq_ignore_ascii_case("target"));
    if has_format_param {
        return None;
    }
    parsed.query_pairs_mut().append_pair("flag", "clash");
    Some(parsed.into())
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
    use std::net::IpAddr;

    use verve_kernel::DnsQueryResult;

    use super::*;
    use crate::direct_bypass::{extract_dns_ips, should_apply_direct_bypass};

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

    #[tokio::test]
    async fn reqwest_fetcher_preserves_headers_across_redirects_and_handles_304_and_encodings() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // 1. 302 redirect preserving subscription-userinfo, profile-title, update-interval, web-page-url
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // Hop 1: 302 with metadata headers
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\n\
                     Location: http://{addr}/final.yaml\r\n\
                     subscription-userinfo: upload=10; download=20; total=100; expire=1735689600000\r\n\
                     profile-title: Base64:5py65Zy6\r\n\
                     profile-update-interval: 12\r\n\
                     profile-web-page-url: https://panel.example.com\r\n\
                     Content-Length: 0\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
            // Hop 2: 200 with Base64-wrapped Clash YAML and NO metadata headers
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                // Base64 of "proxies:\n  - { name: hk, type: direct }\n"
                let b64_yaml = "cHJveGllczoKICAtIHsgbmFtZTogaGssIHR5cGU6IGRpcmVjdCB9Cg==";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b64_yaml}",
                    b64_yaml.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let fetcher = ReqwestSubscriptionFetcher::new();
        let details = fetcher
            .fetch_detailed_with_options(&format!("http://{addr}/start"), &FetchOptions::default())
            .await
            .expect("redirected base64 clash yaml must succeed");
        let _ = server.await;
        assert!(!details.not_modified);
        assert!(details.subscription.raw_yaml.contains("name: hk"));
        assert_eq!(details.subscription.suggested_name.as_deref(), Some("机场"));
        assert_eq!(details.update_interval_mins, Some(720));
        assert_eq!(
            details.web_page_url.as_deref(),
            Some("https://panel.example.com")
        );
        let usage = details.subscription.usage.expect("usage preserved");
        assert_eq!(usage.expire_unix_secs, Some(1_735_689_600));

        // 2. HTTP 304 Not Modified returns not_modified = true
        let listener304 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr304 = listener304.local_addr().unwrap();
        let server304 = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener304.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });
        let details304 = fetcher
            .fetch_detailed_with_options(&format!("http://{addr304}/sub"), &FetchOptions::default())
            .await
            .expect("304 must succeed");
        let _ = server304.await;
        assert!(details304.not_modified);

        // 3. UTF-16LE BOM response body decodes cleanly
        let listener16 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr16 = listener16.local_addr().unwrap();
        let server16 = tokio::spawn(async move {
            if let Ok((mut s, _)) = listener16.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let yaml = "proxies:\n  - { name: utf16, type: direct }\n";
                let mut body = vec![0xFFu8, 0xFEu8];
                for u in yaml.encode_utf16() {
                    body.extend_from_slice(&u.to_le_bytes());
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/yaml; charset=utf-16le\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body).await;
            }
        });
        let details16 = fetcher
            .fetch_detailed_with_options(&format!("http://{addr16}/sub"), &FetchOptions::default())
            .await
            .expect("UTF-16LE body must decode");
        let _ = server16.await;
        assert!(details16.subscription.raw_yaml.contains("name: utf16"));
    }

    #[test]
    fn wave2_parsing_edge_cases_userinfo_titles_ipv6_deeplinks_and_validation() {
        // userinfo: > i64::MAX total saturates / omits cleanly, 13-digit ms expire normalized
        let huge_total = (i64::MAX as u64) + 12345;
        let info = parse_subscription_userinfo(&format!(
            "upload=1; download=2; total={huge_total}; expire=1800000000000"
        ))
        .expect("huge userinfo parses");
        assert_eq!(info.total_bytes, None);
        assert_eq!(info.expire_unix_secs, Some(1_800_000_000));

        // profile-title: percent-encoded, case-insensitive Base64:, RFC 2047
        assert_eq!(
            infer_profile_name("https://example.com", Some("%E6%9C%BA%E5%9C%BA"), None).as_deref(),
            Some("机场")
        );
        assert_eq!(
            infer_profile_name("https://example.com", Some("BASE64:5py65Zy6"), None).as_deref(),
            Some("机场")
        );
        assert_eq!(
            infer_profile_name("https://example.com", Some("=?UTF-8?B?5py65Zy6?="), None)
                .as_deref(),
            Some("机场")
        );

        // IPv6 host inference
        assert_eq!(
            infer_profile_name("http://[::1]:8080/", None, None).as_deref(),
            Some("::1")
        );

        // Deep links: unencoded &, literal +, and extended schemes
        let dl1 = parse_deep_link_import_url(
            "mihomo://install-config?url=https://sub.example.com/get?token=a+b&flag=clash&name=My+Sub",
        )
        .expect("mihomo deep link");
        assert_eq!(dl1.url, "https://sub.example.com/get?token=a+b&flag=clash");
        assert_eq!(dl1.name.as_deref(), Some("My Sub"));

        let dl2 = parse_deep_link_import_url(
            "clashmeta://install-config?url=https%3A%2F%2Fsub.example.com%2Fp%3Fk%3Dv",
        )
        .expect("clashmeta deep link");
        assert_eq!(dl2.url, "https://sub.example.com/p?k=v");

        let dl3 = parse_deep_link_import_url(
            "verve://install-config?url=https://sub.example.com/v&name=VerveSub",
        )
        .expect("verve deep link");
        assert_eq!(dl3.url, "https://sub.example.com/v");
        assert_eq!(dl3.name.as_deref(), Some("VerveSub"));

        // proxies: null and HTML with colon rejected
        assert!(validate_remote_profile_yaml("proxies: null\nrules: []\n").is_err());
        assert!(
            validate_profile_yaml("<html><title>Error: 403</title></html>").is_err(),
            "HTML containing colons must be rejected"
        );

        // Non-network error classification short-circuits fallback
        assert!(is_non_network_subscription_error(&CoreError::Subscription(
            "subscription server returned HTTP 404 Not Found".into()
        )));
        assert!(is_non_network_subscription_error(&CoreError::Subscription(
            "invalid YAML subscription document".into()
        )));
        assert!(!is_non_network_subscription_error(
            &CoreError::Subscription("request timed out".into())
        ));
    }

    #[test]
    fn extract_dns_ips_skips_cname_and_fake_ips() {
        use verve_kernel::DnsAnswer;

        let v4_result = DnsQueryResult {
            status: 0,
            answers: vec![
                DnsAnswer {
                    name: "sub.example.".into(),
                    record_type: 5,
                    ttl: 600,
                    data: "edge.example.".into(),
                },
                DnsAnswer {
                    name: "edge.example.".into(),
                    record_type: 1,
                    ttl: 1,
                    data: "198.18.0.185".into(),
                },
                DnsAnswer {
                    name: "edge.example.".into(),
                    record_type: 1,
                    ttl: 60,
                    data: "23.129.140.247".into(),
                },
            ],
            comment: None,
        };
        assert_eq!(
            extract_dns_ips(&v4_result, false),
            vec!["23.129.140.247".parse::<IpAddr>().unwrap()]
        );

        let v6_result = DnsQueryResult {
            status: 0,
            answers: vec![
                DnsAnswer {
                    name: "sub.example.".into(),
                    record_type: 28,
                    ttl: 1,
                    data: "2001:2::6d".into(),
                },
                DnsAnswer {
                    name: "sub.example.".into(),
                    record_type: 28,
                    ttl: 1,
                    data: "fc00::12".into(),
                },
                DnsAnswer {
                    name: "sub.example.".into(),
                    record_type: 28,
                    ttl: 60,
                    data: "2606:4700::6810:1".into(),
                },
            ],
            comment: None,
        };
        assert_eq!(
            extract_dns_ips(&v6_result, true),
            vec!["2606:4700::6810:1".parse::<IpAddr>().unwrap()]
        );
    }

    #[test]
    fn direct_bypass_skips_loopback_and_mismatched_ip_families() {
        let local_v4: IpAddr = "10.18.172.140".parse().unwrap();
        let local_v6: IpAddr = "240e:3b7::1".parse().unwrap();

        assert!(should_apply_direct_bypass(
            "https://sub.example/link",
            local_v4
        ));
        assert!(should_apply_direct_bypass(
            "https://23.129.140.247/link",
            local_v4
        ));
        assert!(!should_apply_direct_bypass(
            "http://127.0.0.1:8080/sub",
            local_v4
        ));
        assert!(!should_apply_direct_bypass(
            "http://localhost:8080/sub",
            local_v4
        ));
        assert!(!should_apply_direct_bypass(
            "http://[::1]:8080/sub",
            local_v6
        ));
        assert!(!should_apply_direct_bypass(
            "https://[2606:4700::1]/sub",
            local_v4
        ));
        assert!(!should_apply_direct_bypass(
            "https://23.129.140.247/sub",
            local_v6
        ));
        assert!(!should_apply_direct_bypass(
            "https://198.18.0.185/sub",
            local_v4
        ));
    }

    #[tokio::test]
    async fn reqwest_fetcher_uses_direct_bypass_resolver_and_dual_stack_fallback() {
        let (raw_url, server) = serve_once(Vec::new(), "proxies: []\nrules: []\n").await;
        let parsed = reqwest::Url::parse(&raw_url).expect("valid server url");
        let port = parsed.port().expect("ephemeral port");
        let host_url = format!("http://sub-bypass.invalid:{port}/api/v1/client/subscribe?token=x");

        let lookup: DirectDnsLookup = Arc::new(|host, want_ipv6| {
            Box::pin(async move {
                assert_eq!(host, "sub-bypass.invalid");
                if want_ipv6 {
                    vec!["2001:2::6d".parse().unwrap()]
                } else {
                    vec![
                        "198.18.0.185".parse().unwrap(),
                        "127.0.0.1".parse().unwrap(),
                    ]
                }
            })
        });
        let options = FetchOptions {
            direct_bypass: Some(
                DirectBypass::with_dns_lookup("::1".parse().unwrap(), lookup)
                    .with_fallback_local_addr(Some("127.0.0.1".parse().unwrap())),
            ),
            ..FetchOptions::default()
        };

        let details = ReqwestSubscriptionFetcher::new()
            .fetch_detailed_with_options(&host_url, &options)
            .await
            .expect("direct bypass should filter fake IPs and fall back across IP families");
        let _ = server.await;
        assert!(details.subscription.raw_yaml.starts_with("proxies:"));
    }

    #[tokio::test]
    async fn reqwest_fetcher_surfaces_error_source_chain_without_leaking_url_tokens() {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            drop(sock);
        });

        let url = format!("http://{addr}/link/SUPER_SECRET_TOKEN_999?clash=3");
        let err = ReqwestSubscriptionFetcher::new()
            .fetch_detailed_with_options(&url, &FetchOptions::default())
            .await
            .expect_err("abrupt server close must fail");
        let _ = server.await;

        let msg = err.to_string();
        assert!(
            !msg.contains("SUPER_SECRET_TOKEN_999"),
            "subscription token must not leak in error: {msg}"
        );
        assert!(
            msg.contains("error sending request:")
                && msg.len()
                    > "subscription error: HTTP request failed: error sending request".len(),
            "error must include underlying transport cause: {msg}"
        );
    }
}
