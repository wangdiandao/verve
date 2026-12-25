//! `MihomoKernel` control-plane client implementing [`verve_kernel::ProxyKernel`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DnsQueryResult, KernelCapabilities, KernelConfigReadback,
    KernelError, LogLevel, ProviderKind, ProxyKernel, ProxyMode, ProxyProviderInfo, ProxyTopology,
    RuleSnapshot, TelemetryEvent, TelemetryKind, TelemetryStream,
};

use crate::preflight::PreflightCache;
use crate::schema::{
    ConfigsResponse, DelayResponse, DnsQueryResponse, ErrorMessageResponse, PatchModeRequest,
    ProxiesResponse, ProxyProvidersResponse, ReloadConfigRequest, RuleProvidersResponse,
    RulesResponse, SelectProxyRequest, VersionResponse, decode_group_delay_response,
    into_rule_snapshot, parse_telemetry_frame,
};
use crate::transport::{
    HttpResponse, IpcStream, encode_segment, open_websocket, send_http_request,
};

/// Default timeout for fast Mihomo REST control-plane requests.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout for heavy Mihomo operations such as `PUT /configs?force=true`
/// and proxy/rule provider updates.
pub const DEFAULT_RELOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Default timeout for `mihomo -t` configuration preflight checks.
///
/// Generous enough to accommodate first-time GeoIP/GeoSite database or remote
/// provider downloads without prematurely killing the validation process.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(60);

/// Interval between WebSocket Ping keepalive frames on telemetry streams.
const WS_PING_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum idle duration without receiving any WebSocket frame (including Pong)
/// before terminating the stream with [`KernelError::Timeout`] so callers reconnect
/// cleanly after OS sleep/wake or a half-open IPC pipe.
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// Configuration for connecting to and validating a Mihomo proxy kernel instance.
#[derive(Clone, PartialEq, Eq)]
pub struct MihomoKernelConfig {
    /// Filesystem path to the Mihomo executable used for `-t` preflight checks.
    pub binary_path: PathBuf,
    /// Working directory passed via `-d` during preflight checks.
    pub work_dir: PathBuf,
    /// Local Named Pipe or Unix Domain Socket endpoint for Mihomo's controller API.
    pub endpoint: ControlEndpoint,
    /// Optional Bearer secret configured on Mihomo's REST/WebSocket controller.
    pub secret: Option<String>,
    /// Per-request IPC connect and response timeout for fast REST calls.
    pub request_timeout: Duration,
    /// Timeout for slow control-plane mutations (`PUT /configs?force=true`, provider updates).
    pub reload_timeout: Duration,
    /// Timeout for `mihomo -t` configuration preflight validation.
    pub preflight_timeout: Duration,
}

impl fmt::Debug for MihomoKernelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_secret = self
            .secret
            .as_deref()
            .map(|s| if s.is_empty() { "" } else { "[REDACTED]" });
        f.debug_struct("MihomoKernelConfig")
            .field("binary_path", &self.binary_path)
            .field("work_dir", &self.work_dir)
            .field("endpoint", &self.endpoint)
            .field("secret", &redacted_secret)
            .field("request_timeout", &self.request_timeout)
            .field("reload_timeout", &self.reload_timeout)
            .field("preflight_timeout", &self.preflight_timeout)
            .finish()
    }
}

impl Default for MihomoKernelConfig {
    fn default() -> Self {
        Self {
            binary_path: PathBuf::new(),
            work_dir: PathBuf::new(),
            endpoint: ControlEndpoint::default_for_session("default"),
            secret: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            reload_timeout: DEFAULT_RELOAD_TIMEOUT,
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
        }
    }
}

/// Mihomo control-plane adapter implementing [`ProxyKernel`].
#[derive(Clone)]
pub struct MihomoKernel {
    config: MihomoKernelConfig,
    secret: Arc<RwLock<Option<String>>>,
    log_level: Arc<RwLock<LogLevel>>,
    preflight_cache: Arc<PreflightCache>,
}

impl fmt::Debug for MihomoKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_secret = self
            .secret
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|_| "[REDACTED]");
        let log_level = *self
            .log_level
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f.debug_struct("MihomoKernel")
            .field("config", &self.config)
            .field("secret", &redacted_secret)
            .field("log_level", &log_level)
            .field("preflight_cache", &self.preflight_cache)
            .finish()
    }
}

fn normalize_secret(secret: Option<String>) -> Option<String> {
    secret.filter(|s| !s.is_empty())
}

impl MihomoKernel {
    /// Creates a new [`MihomoKernel`] client from the supplied configuration.
    pub fn new(config: MihomoKernelConfig) -> Self {
        let initial_secret = normalize_secret(config.secret.clone());
        Self {
            config,
            secret: Arc::new(RwLock::new(initial_secret)),
            log_level: Arc::new(RwLock::new(LogLevel::Info)),
            preflight_cache: Arc::new(PreflightCache::default()),
        }
    }

    /// Returns a new client for `config` that keeps this client's current Bearer secret, `/logs`
    /// severity, and `mihomo -t` preflight result cache (used when the binary path or control
    /// endpoint changes at runtime).
    pub fn reconfigured(&self, mut config: MihomoKernelConfig) -> Self {
        config.secret = self.current_secret();
        let next = Self {
            preflight_cache: Arc::clone(&self.preflight_cache),
            ..Self::new(config)
        };
        next.set_log_level(self.log_level());
        next
    }

    /// Returns a reference to the underlying kernel configuration.
    pub fn config(&self) -> &MihomoKernelConfig {
        &self.config
    }

    /// Returns the currently active Bearer secret used for controller IPC requests and streams.
    pub fn current_secret(&self) -> Option<String> {
        self.secret
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Dynamically updates the Bearer secret sent on subsequent controller IPC requests and streams.
    ///
    /// Empty strings are normalized to `None` (no `Authorization` header).
    pub fn set_secret(&self, secret: Option<String>) {
        let mut guard = self
            .secret
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = normalize_secret(secret);
    }

    /// Returns the minimum severity requested by newly opened `/logs` telemetry streams.
    pub fn log_level(&self) -> LogLevel {
        *self
            .log_level
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Updates the minimum severity requested by subsequently opened `/logs` telemetry streams.
    pub fn set_log_level(&self, level: LogLevel) {
        *self
            .log_level
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = level;
    }

    /// Queries `GET /version` and returns Mihomo's reported version string.
    pub async fn fetch_version(&self) -> Result<String, KernelError> {
        let resp: VersionResponse = self
            .request_json(
                Method::GET,
                "/version",
                None::<&()>,
                self.config.request_timeout,
            )
            .await?;
        Ok(resp.version)
    }

    /// Polls `GET /version` and `GET /proxies` with short backoff until Mihomo's controller
    /// responds and its proxy topology is initialized, or `timeout` elapses.
    ///
    /// Checking `GET /proxies` after `GET /version` prevents a real Mihomo startup race where
    /// the controller pipe accepts `/version` a few milliseconds before `updateProxies` finishes
    /// registering proxy groups.
    pub async fn wait_until_ready(&self, timeout: Duration) -> Result<String, KernelError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut backoff = Duration::from_millis(25);

        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(KernelError::Timeout);
            }
            let remaining = deadline - now;
            let attempt_timeout = remaining.min(self.config.request_timeout);

            match tokio::time::timeout(attempt_timeout, self.fetch_version()).await {
                Ok(Ok(version)) => {
                    let proxy_remaining =
                        deadline.saturating_duration_since(tokio::time::Instant::now());
                    if proxy_remaining.is_zero() {
                        return Err(KernelError::Timeout);
                    }
                    let proxy_timeout = proxy_remaining.min(self.config.request_timeout);
                    match tokio::time::timeout(proxy_timeout, ProxyKernel::fetch_proxies(self))
                        .await
                    {
                        Ok(Ok(topology))
                            if !topology.groups.is_empty() || !topology.nodes.is_empty() =>
                        {
                            return Ok(version);
                        }
                        Ok(Ok(_)) => {
                            tracing::debug!(
                                "mihomo /version responded but proxy topology not yet initialized"
                            );
                        }
                        Ok(Err(err)) => {
                            tracing::debug!(
                                error = %err,
                                "mihomo /proxies readiness probe not ready yet"
                            );
                        }
                        Err(_) => {
                            tracing::debug!("mihomo /proxies readiness probe timed out");
                        }
                    }
                }
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "mihomo controller not ready yet");
                }
                Err(_) => {
                    tracing::debug!("mihomo readiness probe timed out");
                }
            }

            let now_after = tokio::time::Instant::now();
            if now_after >= deadline {
                return Err(KernelError::Timeout);
            }
            let sleep_for = backoff.min(deadline - now_after);
            tokio::time::sleep(sleep_for).await;
            backoff = (backoff * 2).min(Duration::from_millis(150));
        }
    }

    /// Switches Mihomo's global routing mode via `PATCH /configs`.
    pub async fn set_mode(&self, mode: ProxyMode) -> Result<(), KernelError> {
        let body = PatchModeRequest { mode };
        self.request_empty(
            Method::PATCH,
            "/configs",
            Some(&body),
            self.config.request_timeout,
        )
        .await
    }

    fn effective_reload_timeout(&self) -> Duration {
        if self.config.reload_timeout.is_zero() {
            DEFAULT_RELOAD_TIMEOUT
        } else {
            self.config.reload_timeout
        }
    }

    async fn request_raw<B: Serialize>(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<HttpResponse, KernelError> {
        let payload = match body {
            Some(value) => Some(Bytes::from(serde_json::to_vec(value).map_err(|err| {
                KernelError::Protocol(format!("failed to serialize request body: {err}"))
            })?)),
            None => None,
        };

        let secret = self.current_secret();
        send_http_request(
            &self.config.endpoint,
            secret.as_deref(),
            timeout,
            method,
            path_and_query,
            payload,
        )
        .await
    }

    async fn request_empty<B: Serialize>(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<(), KernelError> {
        let resp = self
            .request_raw(method.clone(), path_and_query, body, timeout)
            .await?;
        if resp.status.is_success() {
            Ok(())
        } else {
            Err(api_status_error(&method, path_and_query, resp))
        }
    }

    async fn request_json<B: Serialize, R: DeserializeOwned>(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<R, KernelError> {
        let resp = self
            .request_raw(method.clone(), path_and_query, body, timeout)
            .await?;
        if !resp.status.is_success() {
            return Err(api_status_error(&method, path_and_query, resp));
        }

        serde_json::from_slice(&resp.body).map_err(|err| {
            KernelError::Protocol(format!(
                "failed to decode JSON response for {method} {path_and_query}: {err}"
            ))
        })
    }
}

fn api_status_error(method: &Method, path_and_query: &str, resp: HttpResponse) -> KernelError {
    let detail = serde_json::from_slice::<ErrorMessageResponse>(&resp.body)
        .ok()
        .and_then(|err| err.message)
        .filter(|msg| !msg.trim().is_empty())
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(&resp.body).trim().to_string();
            if text.is_empty() {
                resp.status
                    .canonical_reason()
                    .unwrap_or("unexpected HTTP status")
                    .to_string()
            } else {
                text
            }
        });

    KernelError::Protocol(format!(
        "mihomo API {method} {path_and_query} failed with {}: {detail}",
        resp.status
    ))
}

impl ProxyKernel for MihomoKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_tun: true,
            supports_traffic_stream: true,
            supports_memory_stream: true,
            supports_connections_stream: true,
            supports_logs_stream: true,
            supports_delay_test: true,
            supports_providers: true,
        }
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        MihomoKernel::fetch_version(self).await.map(Some)
    }

    async fn validate_config(&self, path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        self.preflight_cache
            .run(
                &self.config.binary_path,
                &self.config.work_dir,
                path,
                self.config.preflight_timeout,
            )
            .await
    }

    async fn reload_config(&self, path: &Path) -> Result<(), KernelError> {
        let path_str = path.to_string_lossy();
        let body = ReloadConfigRequest {
            path: path_str.as_ref(),
        };
        self.request_empty(
            Method::PUT,
            "/configs?force=true",
            Some(&body),
            self.effective_reload_timeout(),
        )
        .await
    }

    async fn set_mode(&self, mode: ProxyMode) -> Result<(), KernelError> {
        MihomoKernel::set_mode(self, mode).await
    }

    async fn patch_config(&self, patch: &serde_json::Value) -> Result<(), KernelError> {
        if !patch.is_object() {
            return Err(KernelError::Protocol(
                "PATCH /configs body must be a JSON object".into(),
            ));
        }
        // Re-creating listeners or the TUN device can take longer than a plain REST call.
        self.request_empty(
            Method::PATCH,
            "/configs",
            Some(patch),
            self.effective_reload_timeout(),
        )
        .await
    }

    async fn fetch_config(&self) -> Result<Option<KernelConfigReadback>, KernelError> {
        let raw: ConfigsResponse = self
            .request_json(
                Method::GET,
                "/configs",
                None::<&()>,
                self.config.request_timeout,
            )
            .await?;
        Ok(Some(raw.into_readback()))
    }

    async fn fetch_tun_active(&self) -> Result<Option<bool>, KernelError> {
        Ok(self.fetch_config().await?.map(|cfg| cfg.tun_enabled))
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let raw: ProxiesResponse = self
            .request_json(
                Method::GET,
                "/proxies",
                None::<&()>,
                self.config.request_timeout,
            )
            .await?;
        Ok(raw.into_topology())
    }

    async fn fetch_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, KernelError> {
        let raw = self
            .request_raw(
                Method::GET,
                "/providers/proxies",
                None::<&()>,
                self.config.request_timeout,
            )
            .await?;
        if raw.status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !raw.status.is_success() {
            return Err(api_status_error(&Method::GET, "/providers/proxies", raw));
        }
        let parsed: ProxyProvidersResponse = serde_json::from_slice(&raw.body).map_err(|err| {
            KernelError::Protocol(format!(
                "failed to decode JSON response for GET /providers/proxies: {err}"
            ))
        })?;
        Ok(parsed.into_providers())
    }

    async fn health_check_proxy_provider(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<(), KernelError> {
        let timeout_ms = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        let trimmed_url = url.trim();
        let path = if trimmed_url.is_empty() {
            format!(
                "/providers/proxies/{}/healthcheck?timeout={timeout_ms}",
                encode_segment(name),
            )
        } else {
            format!(
                "/providers/proxies/{}/healthcheck?url={}&timeout={timeout_ms}",
                encode_segment(name),
                encode_segment(trimmed_url),
            )
        };
        let http_timeout = self
            .config
            .request_timeout
            .max(self.effective_reload_timeout())
            .max(timeout.saturating_add(Duration::from_secs(15)));
        self.request_empty(Method::GET, &path, None::<&()>, http_timeout)
            .await
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        let path = format!("/proxies/{}", encode_segment(group));
        let body = SelectProxyRequest { name };
        self.request_empty(Method::PUT, &path, Some(&body), self.config.request_timeout)
            .await
    }

    async fn unfix_proxy(&self, group: &str) -> Result<(), KernelError> {
        let path = format!("/proxies/{}", encode_segment(group));
        self.request_empty(
            Method::DELETE,
            &path,
            None::<&()>,
            self.config.request_timeout,
        )
        .await
    }

    fn set_secret(&self, secret: Option<String>) {
        MihomoKernel::set_secret(self, secret);
    }

    fn set_log_level(&self, level: LogLevel) {
        MihomoKernel::set_log_level(self, level);
    }

    async fn test_delay(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<u16, KernelError> {
        let timeout_ms = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        let path = format!(
            "/proxies/{}/delay?url={}&timeout={timeout_ms}",
            encode_segment(name),
            encode_segment(url)
        );
        let http_timeout = self
            .config
            .request_timeout
            .max(timeout.saturating_add(Duration::from_secs(2)));

        let resp: DelayResponse = self
            .request_json(Method::GET, &path, None::<&()>, http_timeout)
            .await?;
        u16::try_from(resp.delay).map_err(|_| {
            KernelError::Protocol(format!(
                "measured delay {}ms for `{name}` exceeds u16::MAX",
                resp.delay
            ))
        })
    }

    async fn test_group_delay(
        &self,
        group: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, u16>, KernelError> {
        let timeout_ms = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        let trimmed_url = url.trim();
        let path = if trimmed_url.is_empty() {
            format!(
                "/group/{}/delay?timeout={timeout_ms}",
                encode_segment(group),
            )
        } else {
            format!(
                "/group/{}/delay?url={}&timeout={timeout_ms}",
                encode_segment(group),
                encode_segment(trimmed_url),
            )
        };
        let http_timeout = self
            .config
            .request_timeout
            .max(timeout.saturating_add(Duration::from_secs(10)));

        let resp = self
            .request_raw(Method::GET, &path, None::<&()>, http_timeout)
            .await?;
        if !resp.status.is_success() {
            return Err(api_status_error(&Method::GET, &path, resp));
        }
        decode_group_delay_response(&resp.body).map_err(|err| {
            KernelError::Protocol(format!(
                "failed to decode JSON response for GET {path}: {err}"
            ))
        })
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        let rules_resp: RulesResponse = self
            .request_json(
                Method::GET,
                "/rules",
                None::<&()>,
                self.config.request_timeout,
            )
            .await?;

        let providers_raw = self
            .request_raw(
                Method::GET,
                "/providers/rules",
                None::<&()>,
                self.config.request_timeout,
            )
            .await;

        let providers_resp = match providers_raw {
            Ok(resp) if resp.status.is_success() => Some(
                serde_json::from_slice::<RuleProvidersResponse>(&resp.body).map_err(|err| {
                    KernelError::Protocol(format!(
                        "failed to decode JSON response for GET /providers/rules: {err}"
                    ))
                })?,
            ),
            Ok(resp) if resp.status == StatusCode::NOT_FOUND => None,
            Ok(resp) => return Err(api_status_error(&Method::GET, "/providers/rules", resp)),
            Err(err) => {
                tracing::debug!(error = %err, "best-effort GET /providers/rules failed");
                None
            }
        };

        Ok(into_rule_snapshot(rules_resp, providers_resp))
    }

    async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
        let prefix = match kind {
            ProviderKind::Proxy => "/providers/proxies",
            ProviderKind::Rule => "/providers/rules",
        };
        let path = format!("{prefix}/{}", encode_segment(name));
        self.request_empty(
            Method::PUT,
            &path,
            None::<&()>,
            self.effective_reload_timeout(),
        )
        .await
    }

    async fn update_geodata(&self) -> Result<(), KernelError> {
        let timeout = self
            .config
            .preflight_timeout
            .max(self.config.request_timeout);
        self.request_empty(Method::POST, "/configs/geo", None::<&()>, timeout)
            .await
    }

    async fn query_dns(
        &self,
        name: &str,
        record_type: &str,
    ) -> Result<DnsQueryResult, KernelError> {
        let path = format!(
            "/dns/query?name={}&type={}",
            encode_segment(name),
            encode_segment(record_type)
        );
        let resp: DnsQueryResponse = self
            .request_json(Method::GET, &path, None::<&()>, self.config.request_timeout)
            .await?;
        Ok(resp.into_dns_query_result())
    }

    async fn flush_fakeip_cache(&self) -> Result<(), KernelError> {
        self.request_empty(
            Method::POST,
            "/cache/fakeip/flush",
            None::<&()>,
            self.config.request_timeout,
        )
        .await
    }

    async fn flush_dns_cache(&self) -> Result<(), KernelError> {
        self.request_empty(
            Method::POST,
            "/cache/dns/flush",
            None::<&()>,
            self.config.request_timeout,
        )
        .await
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        let path = match id {
            Some(conn_id) => {
                // Mihomo looks up raw UUIDs and returns 204 even for an unmatched ID.
                const ENCODE_ID: &percent_encoding::AsciiSet =
                    &percent_encoding::NON_ALPHANUMERIC.remove(b'-');
                format!(
                    "/connections/{}",
                    percent_encoding::utf8_percent_encode(conn_id, ENCODE_ID)
                )
            }
            None => "/connections".to_string(),
        };
        self.request_empty(
            Method::DELETE,
            &path,
            None::<&()>,
            self.config.request_timeout,
        )
        .await
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        let path = telemetry_path(kind, self.log_level());

        let secret = self.current_secret();
        let ws = open_websocket(
            &self.config.endpoint,
            secret.as_deref(),
            self.config.request_timeout,
            path,
        )
        .await?;

        Ok(telemetry_stream_from_ws(kind, ws))
    }
}

/// Parses a telemetry text frame, skipping (and logging) frames that fail to decode so a
/// single malformed or unexpected payload never tears down an otherwise healthy stream.
fn parse_frame_or_skip(kind: TelemetryKind, text: &str) -> Option<TelemetryEvent> {
    match parse_telemetry_frame(kind, text) {
        Ok(event) => Some(event),
        Err(err) => {
            tracing::debug!(?kind, error = %err, "skipping unparsable telemetry frame");
            None
        }
    }
}

/// Maps a [`TelemetryKind`] to its Mihomo WebSocket path. `/logs` carries the configured
/// minimum severity: Mihomo broadcasts every log event to subscribers regardless of the
/// config `log-level` and filters only by this query parameter (defaulting to `info`).
fn telemetry_path(kind: TelemetryKind, log_level: LogLevel) -> &'static str {
    match kind {
        TelemetryKind::Traffic => "/traffic",
        TelemetryKind::Memory => "/memory",
        TelemetryKind::Connections => "/connections",
        TelemetryKind::Logs => match log_level {
            LogLevel::Debug => "/logs?level=debug",
            LogLevel::Info => "/logs?level=info",
            LogLevel::Warning => "/logs?level=warning",
            LogLevel::Error => "/logs?level=error",
            LogLevel::Silent => "/logs?level=silent",
        },
    }
}

fn telemetry_stream_from_ws(
    kind: TelemetryKind,
    ws: WebSocketStream<IpcStream>,
) -> TelemetryStream {
    telemetry_stream_from_ws_with_timeouts(kind, ws, WS_PING_INTERVAL, WS_IDLE_TIMEOUT)
}

fn telemetry_stream_from_ws_with_timeouts<S>(
    kind: TelemetryKind,
    ws: WebSocketStream<S>,
    ping_interval: Duration,
    idle_timeout: Duration,
) -> TelemetryStream
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    struct OpenWs<S> {
        ws: Box<WebSocketStream<S>>,
        last_activity: tokio::time::Instant,
        next_ping: tokio::time::Instant,
    }

    enum WsState<S> {
        Open(OpenWs<S>),
        Closed,
    }

    let now = tokio::time::Instant::now();
    let initial = WsState::Open(OpenWs {
        ws: Box::new(ws),
        last_activity: now,
        next_ping: now + ping_interval,
    });

    let stream = futures_util::stream::unfold(initial, move |state| async move {
        let mut open = match state {
            WsState::Open(open) => open,
            WsState::Closed => return None,
        };

        loop {
            let idle_deadline = open.last_activity + idle_timeout;
            let now = tokio::time::Instant::now();
            if now >= idle_deadline {
                return Some((Err(KernelError::Timeout), WsState::Closed));
            }

            let ping_at = open.next_ping.min(idle_deadline);

            tokio::select! {
                biased;
                frame = open.ws.next() => {
                    match frame {
                        Some(Ok(Message::Text(text))) => {
                            let seen = tokio::time::Instant::now();
                            open.last_activity = seen;
                            open.next_ping = seen + ping_interval;
                            if let Some(event) = parse_frame_or_skip(kind, text.as_str()) {
                                return Some((Ok(event), WsState::Open(open)));
                            }
                        }
                        Some(Ok(Message::Binary(bytes))) => {
                            let seen = tokio::time::Instant::now();
                            open.last_activity = seen;
                            open.next_ping = seen + ping_interval;
                            if let Ok(text) = std::str::from_utf8(&bytes)
                                && !text.trim().is_empty()
                                && let Some(event) = parse_frame_or_skip(kind, text)
                            {
                                return Some((Ok(event), WsState::Open(open)));
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let seen = tokio::time::Instant::now();
                            open.last_activity = seen;
                            open.next_ping = seen + ping_interval;
                            let remaining = idle_timeout;
                            match tokio::time::timeout(
                                remaining,
                                open.ws.send(Message::Pong(payload)),
                            )
                            .await
                            {
                                Ok(Ok(())) => {}
                                Ok(Err(err)) => {
                                    return Some((
                                        Err(KernelError::Protocol(format!(
                                            "telemetry websocket pong reply failed: {err}"
                                        ))),
                                        WsState::Closed,
                                    ));
                                }
                                Err(_) => {
                                    return Some((Err(KernelError::Timeout), WsState::Closed));
                                }
                            }
                        }
                        Some(Ok(Message::Pong(_) | Message::Frame(_))) => {
                            open.last_activity = tokio::time::Instant::now();
                        }
                        Some(Ok(Message::Close(_))) | None => return None,
                        Some(Err(err)) => {
                            return Some((
                                Err(KernelError::Protocol(format!(
                                    "telemetry websocket stream error: {err}"
                                ))),
                                WsState::Closed,
                            ));
                        }
                    }
                }
                _ = tokio::time::sleep_until(idle_deadline) => {
                    return Some((Err(KernelError::Timeout), WsState::Closed));
                }
                _ = tokio::time::sleep_until(ping_at) => {
                    let remaining = idle_deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        return Some((Err(KernelError::Timeout), WsState::Closed));
                    }
                    match tokio::time::timeout(remaining, open.ws.send(Message::Ping(Bytes::new()))).await {
                        Ok(Ok(())) => {
                            open.next_ping = tokio::time::Instant::now() + ping_interval;
                        }
                        Ok(Err(err)) => {
                            return Some((
                                Err(KernelError::Protocol(format!(
                                    "telemetry websocket keepalive ping failed: {err}"
                                ))),
                                WsState::Closed,
                            ));
                        }
                        Err(_) => {
                            return Some((Err(KernelError::Timeout), WsState::Closed));
                        }
                    }
                }
            }
        }
    });

    Box::pin(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_secret_updates_shared_state_across_clones_and_normalizes_empty() {
        let kernel = MihomoKernel::new(MihomoKernelConfig {
            binary_path: PathBuf::from("mihomo"),
            work_dir: PathBuf::from("."),
            endpoint: ControlEndpoint::default_for_session("secret-unit"),
            secret: Some("initial-secret".into()),
            request_timeout: Duration::from_secs(2),
            reload_timeout: DEFAULT_RELOAD_TIMEOUT,
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
        });
        let cloned = kernel.clone();
        assert_eq!(kernel.current_secret().as_deref(), Some("initial-secret"));
        assert_eq!(cloned.current_secret().as_deref(), Some("initial-secret"));

        ProxyKernel::set_secret(&kernel, Some("rotated-secret-123".into()));
        assert_eq!(
            cloned.current_secret().as_deref(),
            Some("rotated-secret-123")
        );

        kernel.set_secret(Some(String::new()));
        assert_eq!(cloned.current_secret(), None);
    }

    #[test]
    fn debug_impls_redact_controller_secret() {
        let cfg = MihomoKernelConfig {
            secret: Some("SuperSecretKernelToken#42".into()),
            ..Default::default()
        };
        let cfg_debug = format!("{cfg:?}");
        assert!(
            !cfg_debug.contains("SuperSecretKernelToken#42"),
            "MihomoKernelConfig Debug leaked secret: {cfg_debug}"
        );
        assert!(cfg_debug.contains("[REDACTED]"));

        let kernel = MihomoKernel::new(cfg);
        let initial_debug = format!("{kernel:?}");
        assert!(
            !initial_debug.contains("SuperSecretKernelToken#42"),
            "MihomoKernel Debug leaked initial secret: {initial_debug}"
        );
        assert!(initial_debug.contains("[REDACTED]"));

        kernel.set_secret(Some("RotatedRuntimeSecret#99".into()));
        let rotated_debug = format!("{kernel:?}");
        assert!(
            !rotated_debug.contains("RotatedRuntimeSecret#99"),
            "MihomoKernel Debug leaked rotated secret: {rotated_debug}"
        );
        assert!(rotated_debug.contains("[REDACTED]"));
    }

    #[test]
    fn config_default_sets_expected_timeouts() {
        let cfg = MihomoKernelConfig::default();
        assert_eq!(cfg.request_timeout, DEFAULT_REQUEST_TIMEOUT);
        assert_eq!(cfg.reload_timeout, DEFAULT_RELOAD_TIMEOUT);
        assert_eq!(cfg.reload_timeout, Duration::from_secs(30));
        assert_eq!(cfg.preflight_timeout, DEFAULT_PREFLIGHT_TIMEOUT);
    }

    #[tokio::test]
    async fn ws_stream_keepalive_ping_keeps_idle_stream_open_and_times_out_silent_peer() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        // 1. Live peer responds to Ping with Pong -> stream stays open past idle_timeout.
        let (client_io, server_io) = tokio::io::duplex(4096);
        let client_ws = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let mut server_ws = WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;

        let server_task = tokio::spawn(async move {
            let mut pings_seen = 0usize;
            while let Some(Ok(msg)) = server_ws.next().await {
                if let Message::Ping(payload) = msg {
                    pings_seen += 1;
                    server_ws.send(Message::Pong(payload)).await.unwrap();
                    if pings_seen >= 2 {
                        server_ws
                            .send(Message::Text(r#"{"up":123,"down":456}"#.into()))
                            .await
                            .unwrap();
                        break;
                    }
                }
            }
            pings_seen
        });

        let mut stream = telemetry_stream_from_ws_with_timeouts(
            TelemetryKind::Traffic,
            client_ws,
            Duration::from_millis(30),
            Duration::from_millis(90),
        );
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("must receive traffic sample")
            .expect("stream must yield item")
            .expect("pong keepalive must prevent idle timeout");
        assert_eq!(
            first,
            verve_kernel::TelemetryEvent::Traffic(verve_kernel::TrafficSample {
                up_bps: 123,
                down_bps: 456,
            })
        );
        assert!(server_task.await.unwrap() >= 2);

        // 2. Frozen peer ignores Pings (simulating half-open pipe after OS sleep/wake) -> Timeout.
        let (client_io2, _frozen_server_io) = tokio::io::duplex(4096);
        let client_ws2 = WebSocketStream::from_raw_socket(client_io2, Role::Client, None).await;
        let mut frozen_stream = telemetry_stream_from_ws_with_timeouts(
            TelemetryKind::Traffic,
            client_ws2,
            Duration::from_millis(25),
            Duration::from_millis(80),
        );
        let err = tokio::time::timeout(Duration::from_secs(2), frozen_stream.next())
            .await
            .expect("idle timeout must trigger promptly")
            .expect("stream must yield timeout error")
            .expect_err("frozen peer must produce Timeout error");
        assert!(matches!(err, KernelError::Timeout));
        assert!(
            frozen_stream.next().await.is_none(),
            "stream must terminate cleanly after idle timeout"
        );
    }

    #[test]
    fn logs_telemetry_path_follows_configured_level() {
        let kernel = MihomoKernel::new(MihomoKernelConfig::default());
        assert_eq!(kernel.log_level(), LogLevel::Info);
        assert_eq!(
            telemetry_path(TelemetryKind::Logs, kernel.log_level()),
            "/logs?level=info"
        );

        let cloned = kernel.clone();
        ProxyKernel::set_log_level(&kernel, LogLevel::Warning);
        assert_eq!(cloned.log_level(), LogLevel::Warning);
        assert_eq!(
            telemetry_path(TelemetryKind::Logs, cloned.log_level()),
            "/logs?level=warning"
        );
        assert_eq!(
            telemetry_path(TelemetryKind::Traffic, LogLevel::Debug),
            "/traffic"
        );
        assert_eq!(
            telemetry_path(TelemetryKind::Logs, LogLevel::Silent),
            "/logs?level=silent"
        );
    }

    #[tokio::test]
    async fn ws_stream_propagates_timeout_when_pong_send_blocks() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        // Tiny duplex buffer: server sends a Ping and then stops reading, so the client's Pong
        // reply cannot flush and must surface `KernelError::Timeout` instead of hanging silently.
        let (client_io, server_io) = tokio::io::duplex(64);
        let client_ws = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let mut server_ws = WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;

        let server_task = tokio::spawn(async move {
            // 120-byte ping payload exceeds the 64-byte duplex write buffer on the return Pong.
            let payload = Bytes::from(vec![b'p'; 120]);
            let _ = server_ws.send(Message::Ping(payload)).await;
            // Hold the server half open without reading so client Pong write blocks.
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(server_ws);
        });

        let mut stream = telemetry_stream_from_ws_with_timeouts(
            TelemetryKind::Traffic,
            client_ws,
            Duration::from_secs(5),
            Duration::from_millis(80),
        );
        let err = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("pong timeout must fire promptly")
            .expect("stream must yield timeout error")
            .expect_err("stalled pong reply must surface Timeout");
        assert!(matches!(err, KernelError::Timeout));
        assert!(stream.next().await.is_none());
        server_task.abort();
    }

    #[tokio::test]
    async fn ws_stream_skips_unparsable_frames_without_terminating() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        let (client_io, server_io) = tokio::io::duplex(4096);
        let client_ws = WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
        let mut server_ws = WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;

        let server_task = tokio::spawn(async move {
            server_ws
                .send(Message::Text("not json".into()))
                .await
                .unwrap();
            server_ws
                .send(Message::Text(r#"{"type":"info","payload":"hello"}"#.into()))
                .await
                .unwrap();
        });

        let mut stream = telemetry_stream_from_ws_with_timeouts(
            TelemetryKind::Logs,
            client_ws,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("must receive log entry")
            .expect("stream must yield item")
            .expect("malformed frame must be skipped, not surfaced as an error");
        match first {
            TelemetryEvent::Log(entry) => {
                assert_eq!(entry.level, LogLevel::Info);
                assert_eq!(entry.payload, "hello");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        drop(stream);
        tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .expect("server task must finish")
            .expect("server task must not panic");
    }
}
