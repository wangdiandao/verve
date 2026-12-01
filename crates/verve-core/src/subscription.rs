//! Remote subscription fetching, response header parsing, and YAML validation.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use percent_encoding::percent_decode_str;

use crate::error::CoreError;

const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(20);
const SUBSCRIPTION_USER_AGENT: &str = concat!("Verve/", env!("CARGO_PKG_VERSION"), " (clash.meta)");
const MAX_PROFILE_ID_LEN: usize = 32;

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
}

/// Production [`SubscriptionFetcher`] backed by `reqwest` over `rustls-tls`.
///
/// The default HTTP client is initialized lazily on first use so desktop cold start
/// pays zero TLS/root-certificate setup cost.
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
    /// Creates a new [`ReqwestSubscriptionFetcher`] with a lazy 20s-timeout client and Mihomo-compatible User-Agent.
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
            let trimmed = url.trim();
            if !is_supported_subscription_url(trimmed) {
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
            let userinfo_header = header_to_str(headers, "subscription-userinfo");
            let profile_title = header_to_str(headers, "profile-title");
            let content_disposition = header_to_str(headers, "content-disposition");

            let usage = userinfo_header.and_then(parse_subscription_userinfo);
            let suggested_name = infer_profile_name(trimmed, profile_title, content_disposition);

            let raw_yaml = response
                .text()
                .await
                .map_err(|err| CoreError::Subscription(format!("failed to read body: {err}")))?;

            validate_profile_yaml(&raw_yaml)?;

            Ok(FetchedSubscription {
                raw_yaml,
                suggested_name,
                usage,
            })
        })
    }
}

fn header_to_str<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_supported_subscription_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") && url.len() > "http://".len())
        || (lower.starts_with("https://") && url.len() > "https://".len())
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
