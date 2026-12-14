//! On-demand egress IP & geolocation lookup (zero background polling).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::http::{OutboundHttpOptions, build_outbound_client, format_reqwest_error};
use crate::subscription::{ProxyCredentials, read_response_bytes_capped};

const EXIT_IP_TIMEOUT: Duration = Duration::from_secs(8);
const EXIT_IP_USER_AGENT: &str = concat!("Verve/", env!("CARGO_PKG_VERSION"));
const MAX_EXIT_IP_BODY_BYTES: usize = 1024 * 1024;

/// Default ordered HTTPS endpoints probed on-demand until one yields a valid egress IP.
pub const DEFAULT_EXIT_IP_ENDPOINTS: &[&str] = &[
    "https://ipwho.is/",
    "https://ipapi.co/json/",
    "https://api.ip.sb/geoip",
];

/// Public egress IP and optional geolocation/ISP metadata from an on-demand probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitIpInfo {
    /// Detected public egress IPv4 or IPv6 address.
    pub ip: String,
    /// Country name or ISO code, if reported by the lookup provider.
    pub country: Option<String>,
    /// Region, state, or province name, if reported.
    pub region: Option<String>,
    /// City name, if reported.
    pub city: Option<String>,
    /// ISP or network organization name, if reported.
    pub isp: Option<String>,
    /// Autonomous System Number or label (for example `"AS13335"`), if reported.
    pub asn: Option<String>,
    /// `true` when the lookup routed through Verve's local proxy (`mixed_port`), `false` when direct.
    pub via_proxy: bool,
    /// Unix epoch timestamp in seconds when the probe completed.
    pub checked_at_unix_secs: i64,
}

/// Pluggable on-demand egress IP lookup abstraction.
pub trait ExitIpLookup: Send + Sync + 'static {
    /// Probes the current public egress IP.
    ///
    /// When `proxy_port` is `Some(port)`, the request routes through `http://127.0.0.1:{port}`
    /// and returns `via_proxy = true`. When `None`, the request connects directly without a proxy
    /// and returns `via_proxy = false`.
    fn lookup<'a>(
        &'a self,
        proxy_port: Option<u16>,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>>;

    /// Probes the current public egress IP with optional proxy Basic credentials and cancellation.
    ///
    /// Defaults to delegating to [`Self::lookup`] for backwards compatibility with existing mocks.
    fn lookup_with_options<'a>(
        &'a self,
        proxy_port: Option<u16>,
        _proxy_auth: Option<ProxyCredentials>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>> {
        self.lookup(proxy_port)
    }
}

/// Production [`ExitIpLookup`] backed by `reqwest` with lazy TLS initialization.
#[derive(Debug, Clone)]
pub struct ReqwestExitIpLookup {
    endpoints: Vec<String>,
    timeout: Duration,
    direct_client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for ReqwestExitIpLookup {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestExitIpLookup {
    /// Creates a new [`ReqwestExitIpLookup`] using [`DEFAULT_EXIT_IP_ENDPOINTS`] with an 8s timeout.
    ///
    /// Does not initialize TLS or root certificates until the first on-demand lookup is requested.
    pub fn new() -> Self {
        Self {
            endpoints: DEFAULT_EXIT_IP_ENDPOINTS
                .iter()
                .map(|url| (*url).to_owned())
                .collect(),
            timeout: EXIT_IP_TIMEOUT,
            direct_client: Arc::new(OnceLock::new()),
        }
    }

    /// Creates a [`ReqwestExitIpLookup`] targeting custom probe URLs (useful for tests).
    pub fn with_endpoints(endpoints: Vec<String>, timeout: Duration) -> Self {
        Self {
            endpoints,
            timeout,
            direct_client: Arc::new(OnceLock::new()),
        }
    }

    fn build_client(
        &self,
        proxy_port: Option<u16>,
        proxy_auth: Option<&ProxyCredentials>,
    ) -> Result<reqwest::Client, CoreError> {
        if let Some(port) = proxy_port {
            let proxy_url = format!("http://127.0.0.1:{port}");
            return build_outbound_client(
                OutboundHttpOptions::new(EXIT_IP_USER_AGENT)
                    .timeout(self.timeout)
                    .proxy_url(&proxy_url)
                    .proxy_auth(proxy_auth),
            )
            .map_err(|err| {
                CoreError::ExitIp(format!(
                    "failed to build proxied HTTP client (`{proxy_url}`): {err}"
                ))
            });
        }

        if let Some(client) = self.direct_client.get() {
            return Ok(client.clone());
        }
        let client = build_outbound_client(
            OutboundHttpOptions::new(EXIT_IP_USER_AGENT)
                .timeout(self.timeout)
                .no_proxy(true),
        )
        .map_err(|err| CoreError::ExitIp(format!("failed to build direct HTTP client: {err}")))?;
        Ok(self.direct_client.get_or_init(|| client).clone())
    }
}

impl ExitIpLookup for ReqwestExitIpLookup {
    fn lookup<'a>(
        &'a self,
        proxy_port: Option<u16>,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>> {
        self.lookup_with_options(proxy_port, None, CancellationToken::new())
    }

    fn lookup_with_options<'a>(
        &'a self,
        proxy_port: Option<u16>,
        proxy_auth: Option<ProxyCredentials>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>> {
        Box::pin(async move {
            if self.endpoints.is_empty() {
                return Err(CoreError::ExitIp(
                    "no exit IP probe endpoints configured".into(),
                ));
            }
            if cancel.is_cancelled() {
                return Err(CoreError::ExitIp("exit IP lookup cancelled".into()));
            }

            let client = self.build_client(proxy_port, proxy_auth.as_ref())?;
            let via_proxy = proxy_port.is_some();
            let mut last_error: Option<String> = None;

            for endpoint in &self.endpoints {
                let probe = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(CoreError::ExitIp("exit IP lookup cancelled".into()));
                    }
                    res = probe_single_endpoint(&client, endpoint, via_proxy) => res,
                };
                match probe {
                    Ok(info) => return Ok(info),
                    Err(err) => {
                        tracing::debug!(endpoint = %endpoint, error = %err, "exit IP probe endpoint failed");
                        last_error = Some(err);
                    }
                }
            }

            Err(CoreError::ExitIp(last_error.unwrap_or_else(|| {
                "all exit IP probe endpoints failed".into()
            })))
        })
    }
}

async fn probe_single_endpoint(
    client: &reqwest::Client,
    endpoint: &str,
    via_proxy: bool,
) -> Result<ExitIpInfo, String> {
    let resp = client
        .get(endpoint)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|err| {
            format!(
                "request to `{endpoint}` failed: {}",
                format_reqwest_error(err)
            )
        })?;

    if !resp.status().is_success() {
        return Err(format!(
            "`{endpoint}` returned HTTP {}",
            resp.status().as_u16()
        ));
    }

    let bytes = read_response_bytes_capped(resp, MAX_EXIT_IP_BODY_BYTES)
        .await
        .map_err(|err| format!("failed to read response body from `{endpoint}`: {err}"))?;

    parse_exit_ip_json(&bytes, via_proxy, now_unix_secs())
}

/// Parses a JSON payload from common GeoIP/IP-echo services into [`ExitIpInfo`].
pub fn parse_exit_ip_json(
    bytes: &[u8],
    via_proxy: bool,
    checked_at_unix_secs: i64,
) -> Result<ExitIpInfo, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|err| format!("invalid JSON payload: {err}"))?;

    if value.get("success").and_then(serde_json::Value::as_bool) == Some(false) {
        let msg = value
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("lookup provider reported failure");
        return Err(msg.to_owned());
    }

    let ip = first_non_empty_str(&value, &["ip", "query"])
        .ok_or_else(|| "response JSON missing non-empty `ip` field".to_owned())?;

    let country = first_non_empty_str(&value, &["country", "country_name", "country_code"]);
    let region = first_non_empty_str(&value, &["region", "regionName", "region_name"]);
    let city = first_non_empty_str(&value, &["city"]);

    let connection_obj = value.get("connection");
    let isp = first_non_empty_str(&value, &["isp", "org", "organization", "asn_organization"])
        .or_else(|| {
            connection_obj.and_then(|conn| first_non_empty_str(conn, &["isp", "org", "domain"]))
        });

    let asn = extract_asn(&value).or_else(|| connection_obj.and_then(extract_asn));

    Ok(ExitIpInfo {
        ip,
        country,
        region,
        city,
        isp,
        asn,
        via_proxy,
        checked_at_unix_secs,
    })
}

fn first_non_empty_str(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(raw) = value.get(*key).and_then(serde_json::Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn extract_asn(value: &serde_json::Value) -> Option<String> {
    let raw = value.get("asn").or_else(|| value.get("as"))?;
    match raw {
        serde_json::Value::Number(num) => num.as_u64().filter(|&n| n > 0).map(|n| format!("AS{n}")),
        serde_json::Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().all(|c| c.is_ascii_digit()) {
                Some(format!("AS{trimmed}"))
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

/// Deterministic [`ExitIpLookup`] returning a fixed [`ExitIpInfo`] (intended for tests).
#[derive(Debug, Clone)]
pub struct StaticExitIpLookup {
    info: ExitIpInfo,
}

impl StaticExitIpLookup {
    /// Creates a [`StaticExitIpLookup`] that yields `info` (updating `via_proxy` to match the call).
    pub fn new(info: ExitIpInfo) -> Self {
        Self { info }
    }
}

impl ExitIpLookup for StaticExitIpLookup {
    fn lookup<'a>(
        &'a self,
        proxy_port: Option<u16>,
    ) -> Pin<Box<dyn Future<Output = Result<ExitIpInfo, CoreError>> + Send + 'a>> {
        let mut info = self.info.clone();
        info.via_proxy = proxy_port.is_some();
        Box::pin(async move { Ok(info) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipwhois_and_ipapi_and_ipsb_payloads() {
        let ipwhois = br#"{
            "ip": "203.0.113.42",
            "success": true,
            "country": "Japan",
            "region": "Tokyo",
            "city": "Tokyo",
            "connection": {
                "asn": 13335,
                "org": "Cloudflare, Inc.",
                "isp": "Cloudflare"
            }
        }"#;
        let parsed = parse_exit_ip_json(ipwhois, true, 1_700_000_000).expect("ipwho.is parses");
        assert_eq!(parsed.ip, "203.0.113.42");
        assert_eq!(parsed.country.as_deref(), Some("Japan"));
        assert_eq!(parsed.region.as_deref(), Some("Tokyo"));
        assert_eq!(parsed.city.as_deref(), Some("Tokyo"));
        assert_eq!(parsed.isp.as_deref(), Some("Cloudflare"));
        assert_eq!(parsed.asn.as_deref(), Some("AS13335"));
        assert!(parsed.via_proxy);
        assert_eq!(parsed.checked_at_unix_secs, 1_700_000_000);

        let ipapi = br#"{
            "ip": "198.51.100.7",
            "country_name": "Singapore",
            "region": "Central Singapore",
            "city": "Singapore",
            "org": "Example Transit",
            "asn": "AS64500"
        }"#;
        let parsed2 = parse_exit_ip_json(ipapi, false, 1_700_000_001).expect("ipapi.co parses");
        assert_eq!(parsed2.ip, "198.51.100.7");
        assert_eq!(parsed2.country.as_deref(), Some("Singapore"));
        assert_eq!(parsed2.isp.as_deref(), Some("Example Transit"));
        assert_eq!(parsed2.asn.as_deref(), Some("AS64500"));
        assert!(!parsed2.via_proxy);

        let failed = br#"{"success": false, "message": "rate limited"}"#;
        assert!(parse_exit_ip_json(failed, false, 0).is_err());
    }
}
