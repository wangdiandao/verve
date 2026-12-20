//! On-demand egress IP & geolocation lookup (zero background polling).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::http::{OutboundHttpOptions, build_outbound_client, format_reqwest_error};
use crate::subscription::{ProxyCredentials, read_response_bytes_capped};

const EXIT_IP_TIMEOUT: Duration = Duration::from_secs(8);
const EXIT_IP_STAGGER_DELAY: Duration = Duration::from_millis(1200);
const EXIT_IP_USER_AGENT: &str = concat!("Verve/", env!("CARGO_PKG_VERSION"));
const MAX_EXIT_IP_BODY_BYTES: usize = 1024 * 1024;

/// Default ordered HTTPS endpoints probed on-demand with staggered racing until one succeeds.
pub const DEFAULT_EXIT_IP_ENDPOINTS: &[&str] = &[
    "https://ipwho.is/",
    "https://ipapi.co/json/",
    "https://api.ip.sb/geoip",
];

/// Effective outbound route used when probing the public egress IP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitIpRoute {
    /// Probed directly without routing through the local proxy kernel.
    #[default]
    Direct,
    /// Probed through the running proxy kernel while OS System Proxy or TUN is active.
    Proxy,
    /// Probed through the running proxy kernel's `mixed_port` while both OS System Proxy and TUN
    /// are off (only applications explicitly configured for the local port use this exit).
    PortOnly,
}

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
    /// Effective outbound route (`Proxy`, `PortOnly`, or `Direct`).
    #[serde(default)]
    pub route: ExitIpRoute,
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

/// Production [`ExitIpLookup`] backed by `reqwest` with lazy TLS initialization and staggered
/// endpoint racing (1.2 s stagger, first success wins, 8 s total budget).
#[derive(Debug, Clone)]
pub struct ReqwestExitIpLookup {
    endpoints: Vec<String>,
    timeout: Duration,
    stagger: Duration,
    direct_client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for ReqwestExitIpLookup {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestExitIpLookup {
    /// Creates a new [`ReqwestExitIpLookup`] using [`DEFAULT_EXIT_IP_ENDPOINTS`] with a 1.2 s
    /// stagger delay and an 8 s total race budget.
    ///
    /// Does not initialize TLS or root certificates until the first on-demand lookup is requested.
    pub fn new() -> Self {
        Self {
            endpoints: DEFAULT_EXIT_IP_ENDPOINTS
                .iter()
                .map(|url| (*url).to_owned())
                .collect(),
            timeout: EXIT_IP_TIMEOUT,
            stagger: EXIT_IP_STAGGER_DELAY,
            direct_client: Arc::new(OnceLock::new()),
        }
    }

    /// Creates a [`ReqwestExitIpLookup`] targeting custom probe URLs with the default stagger
    /// delay (useful for tests).
    pub fn with_endpoints(endpoints: Vec<String>, timeout: Duration) -> Self {
        Self::with_endpoints_and_stagger(endpoints, timeout, EXIT_IP_STAGGER_DELAY)
    }

    /// Creates a [`ReqwestExitIpLookup`] targeting custom probe URLs with explicit total budget
    /// and stagger interval between endpoint launches.
    pub fn with_endpoints_and_stagger(
        endpoints: Vec<String>,
        timeout: Duration,
        stagger: Duration,
    ) -> Self {
        Self {
            endpoints,
            timeout,
            stagger,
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
            let total_budget = self.timeout;
            let stagger = self.stagger;
            let endpoints = self.endpoints.clone();

            let race = async move {
                let wake_next = Arc::new(Notify::new());
                let mut tasks = FuturesUnordered::new();

                for (idx, endpoint) in endpoints.into_iter().enumerate() {
                    let client = client.clone();
                    let wake = Arc::clone(&wake_next);
                    let delay = stagger.saturating_mul(u32::try_from(idx).unwrap_or(u32::MAX));
                    tasks.push(async move {
                        if !delay.is_zero() {
                            tokio::select! {
                                _ = tokio::time::sleep(delay) => {}
                                _ = wake.notified() => {}
                            }
                        }
                        let res = probe_single_endpoint(&client, &endpoint, via_proxy).await;
                        if res.is_err() {
                            wake.notify_one();
                        }
                        (endpoint, res)
                    });
                }

                let mut last_error: Option<String> = None;
                while let Some((endpoint, probe)) = tasks.next().await {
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
            };

            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ExitIp("exit IP lookup cancelled".into())),
                timed = tokio::time::timeout(total_budget, race) => match timed {
                    Ok(res) => res,
                    Err(_) => Err(CoreError::ExitIp(format!(
                        "exit IP lookup timed out after {}ms",
                        total_budget.as_millis()
                    ))),
                },
            }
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
        route: if via_proxy {
            ExitIpRoute::Proxy
        } else {
            ExitIpRoute::Direct
        },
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
        info.route = if proxy_port.is_some() {
            ExitIpRoute::Proxy
        } else {
            ExitIpRoute::Direct
        };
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

    async fn spawn_mock_http_server(
        delay: Duration,
        status_line: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback mock server");
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf).await;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), handle)
    }

    #[tokio::test]
    async fn staggered_race_returns_first_success_when_primary_is_slow_and_respects_total_budget() {
        use std::time::Instant;

        // 1. Primary stalls 3s; secondary replies immediately once launched after 120ms stagger.
        let (slow_url, slow_srv) = spawn_mock_http_server(
            Duration::from_secs(3),
            "200 OK",
            r#"{"ip":"198.51.100.1","country":"Slowland"}"#,
        )
        .await;
        let (fast_url, fast_srv) = spawn_mock_http_server(
            Duration::from_millis(10),
            "200 OK",
            r#"{"ip":"203.0.113.2","country":"Fastland"}"#,
        )
        .await;

        let lookup = ReqwestExitIpLookup::with_endpoints_and_stagger(
            vec![slow_url, fast_url],
            Duration::from_secs(4),
            Duration::from_millis(120),
        );
        let started = Instant::now();
        let info = lookup.lookup(None).await.expect("fast secondary must win");
        let elapsed = started.elapsed();
        assert_eq!(info.ip, "203.0.113.2");
        assert_eq!(info.country.as_deref(), Some("Fastland"));
        assert_eq!(info.route, ExitIpRoute::Direct);
        assert!(
            elapsed < Duration::from_secs(2),
            "staggered race took too long: {elapsed:?}"
        );
        slow_srv.abort();
        fast_srv.abort();

        // 2. Fast HTTP 500 on primary immediately wakes secondary without waiting the full stagger.
        let (err_url, err_srv) = spawn_mock_http_server(
            Duration::ZERO,
            "500 Internal Server Error",
            r#"{"error":"boom"}"#,
        )
        .await;
        let (ok_url, ok_srv) = spawn_mock_http_server(
            Duration::ZERO,
            "200 OK",
            r#"{"ip":"203.0.113.9","country":"Japan"}"#,
        )
        .await;
        let lookup_fast_fail = ReqwestExitIpLookup::with_endpoints_and_stagger(
            vec![err_url, ok_url],
            Duration::from_secs(4),
            Duration::from_secs(2),
        );
        let fast_fail_start = Instant::now();
        let ok_info = lookup_fast_fail
            .lookup(None)
            .await
            .expect("secondary must succeed after fast 500");
        assert_eq!(ok_info.ip, "203.0.113.9");
        assert!(
            fast_fail_start.elapsed() < Duration::from_millis(1200),
            "fast 500 should wake secondary without waiting full 2s stagger"
        );
        err_srv.abort();
        ok_srv.abort();

        // 3. All 3 endpoints hanging are capped by the single total budget (never 3x serial).
        let (hang1, h1) =
            spawn_mock_http_server(Duration::from_secs(10), "200 OK", r#"{"ip":"1.1.1.1"}"#).await;
        let (hang2, h2) =
            spawn_mock_http_server(Duration::from_secs(10), "200 OK", r#"{"ip":"1.1.1.2"}"#).await;
        let (hang3, h3) =
            spawn_mock_http_server(Duration::from_secs(10), "200 OK", r#"{"ip":"1.1.1.3"}"#).await;
        let budget = Duration::from_millis(400);
        let lookup_budget = ReqwestExitIpLookup::with_endpoints_and_stagger(
            vec![hang1, hang2, hang3],
            budget,
            Duration::from_millis(80),
        );
        let budget_start = Instant::now();
        let err = lookup_budget
            .lookup(None)
            .await
            .expect_err("all-hanging endpoints must time out at total budget");
        let budget_elapsed = budget_start.elapsed();
        assert!(
            err.to_string().contains("timed out"),
            "unexpected timeout error: {err}"
        );
        assert!(
            budget_elapsed < Duration::from_millis(1200),
            "total budget was exceeded: {budget_elapsed:?}"
        );
        h1.abort();
        h2.abort();
        h3.abort();
    }
}
