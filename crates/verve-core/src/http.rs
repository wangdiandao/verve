//! Shared outbound HTTP client builder, proxy/direct fallback helpers, and bounded response
//! readers used across subscription fetching, geo database downloads, update checks, and exit IP
//! lookups.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::StatusCode;

use crate::subscription::ProxyCredentials;

/// Configuration for building a route-aware `reqwest::Client`.
#[derive(Debug, Clone)]
pub(crate) struct OutboundHttpOptions<'a> {
    pub(crate) user_agent: &'a str,
    pub(crate) timeout: Option<Duration>,
    pub(crate) connect_timeout: Option<Duration>,
    pub(crate) proxy_url: Option<&'a str>,
    pub(crate) proxy_auth: Option<&'a ProxyCredentials>,
    pub(crate) no_proxy: bool,
}

impl<'a> OutboundHttpOptions<'a> {
    pub(crate) fn new(user_agent: &'a str) -> Self {
        Self {
            user_agent,
            timeout: None,
            connect_timeout: None,
            proxy_url: None,
            proxy_auth: None,
            no_proxy: false,
        }
    }

    pub(crate) fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub(crate) fn connect_timeout(mut self, connect_timeout: Duration) -> Self {
        self.connect_timeout = Some(connect_timeout);
        self
    }

    pub(crate) fn proxy_url(mut self, proxy_url: &'a str) -> Self {
        self.proxy_url = Some(proxy_url);
        self
    }

    pub(crate) fn proxy_auth(mut self, proxy_auth: Option<&'a ProxyCredentials>) -> Self {
        self.proxy_auth = proxy_auth;
        self
    }

    pub(crate) fn no_proxy(mut self, no_proxy: bool) -> Self {
        self.no_proxy = no_proxy;
        self
    }
}

/// Builds a `reqwest::Client` applying consistent user-agent, timeout, and proxy routing policy.
///
/// Because `reqwest` has `system-proxy` enabled workspace-wide, both explicit `proxy_url` routes
/// and direct (`no_proxy = true`) routes explicitly call `.no_proxy()` first so OS proxy settings
/// never leak into direct or kernel-proxy requests.
pub(crate) fn build_outbound_client(
    opts: OutboundHttpOptions<'_>,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder().user_agent(opts.user_agent);
    if let Some(timeout) = opts.timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(connect_timeout) = opts.connect_timeout {
        builder = builder.connect_timeout(connect_timeout);
    }
    if let Some(proxy_url) = opts.proxy_url {
        let mut proxy = reqwest::Proxy::all(proxy_url)?;
        if let Some(auth) = opts.proxy_auth {
            proxy = proxy.basic_auth(&auth.username, &auth.password);
        }
        builder = builder.no_proxy().proxy(proxy);
    } else if opts.no_proxy {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// Sends a GET request trying, in order:
/// 1. `kernel_proxy` (when `Some`, targeting the running Mihomo `mixed-port` with optional Basic auth),
/// 2. the current OS system proxy (via `reqwest`'s `system-proxy`),
/// 3. a direct `.no_proxy()` connection.
///
/// Loopback URLs always use a single direct `.no_proxy()` request.
pub(crate) async fn send_get_with_proxy_fallback(
    url: &str,
    user_agent: &str,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    headers: &[(&str, &str)],
    kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
) -> Result<reqwest::Response, reqwest::Error> {
    send_get_with_proxy_fallback_inner(
        url,
        user_agent,
        timeout,
        connect_timeout,
        headers,
        kernel_proxy,
        true,
    )
    .await
}

async fn send_get_with_proxy_fallback_inner(
    url: &str,
    user_agent: &str,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    headers: &[(&str, &str)],
    kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
    skip_proxy_for_loopback: bool,
) -> Result<reqwest::Response, reqwest::Error> {
    let send_with_opts = |mut opts: OutboundHttpOptions<'_>| {
        if let Some(t) = timeout {
            opts = opts.timeout(t);
        }
        if let Some(ct) = connect_timeout {
            opts = opts.connect_timeout(ct);
        }
        let client_res = build_outbound_client(opts);
        async move {
            let client = client_res?;
            let mut req = client.get(url);
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            req.send().await
        }
    };

    if skip_proxy_for_loopback && is_loopback_url(url) {
        return send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(true)).await;
    }

    let mut first_err: Option<reqwest::Error> = None;
    let mut proxy_auth_resp: Option<reqwest::Response> = None;

    if let Some((proxy_url, proxy_auth)) = kernel_proxy {
        match send_with_opts(
            OutboundHttpOptions::new(user_agent)
                .proxy_url(proxy_url)
                .proxy_auth(proxy_auth),
        )
        .await
        {
            Ok(resp) if resp.status() != StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
                return Ok(resp);
            }
            Ok(resp) => {
                tracing::debug!(
                    url,
                    proxy_url,
                    "outbound HTTP request via local kernel proxy returned HTTP 407; falling back to OS proxy"
                );
                proxy_auth_resp = Some(resp);
            }
            Err(err) => {
                tracing::debug!(
                    url,
                    proxy_url,
                    error = %format_reqwest_error_ref(&err),
                    "outbound HTTP request via local kernel proxy failed; falling back to OS proxy"
                );
                first_err = Some(err);
            }
        }
    }

    match send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(false)).await {
        Ok(resp) if resp.status() != StatusCode::PROXY_AUTHENTICATION_REQUIRED => Ok(resp),
        Ok(resp) => {
            tracing::debug!(
                url,
                "outbound HTTP request via OS proxy returned HTTP 407; retrying direct without proxy"
            );
            proxy_auth_resp.get_or_insert(resp);
            match send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(true)).await {
                Ok(direct_resp) => Ok(direct_resp),
                Err(_) => Ok(proxy_auth_resp.expect("stored HTTP 407 response")),
            }
        }
        Err(os_err) => {
            tracing::debug!(
                url,
                error = %format_reqwest_error_ref(&os_err),
                "outbound HTTP request via OS proxy failed; retrying direct without proxy"
            );
            let primary_err = first_err.unwrap_or(os_err);
            match send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(true)).await {
                Ok(direct_resp) => Ok(direct_resp),
                Err(_) => {
                    if let Some(resp) = proxy_auth_resp {
                        Ok(resp)
                    } else {
                        Err(primary_err)
                    }
                }
            }
        }
    }
}

/// Formats a `reqwest::Error` with its full `std::error::Error::source()` chain while stripping
/// URLs and query credentials so diagnostics remain actionable without leaking tokens.
pub(crate) fn format_reqwest_error(err: reqwest::Error) -> String {
    let sanitized = err.without_url();
    format_reqwest_error_ref(&sanitized)
}

fn format_reqwest_error_ref(err: &reqwest::Error) -> String {
    let mut parts = vec![redact_urls_in_error_text(&err.to_string())];
    let mut current = std::error::Error::source(err);
    while let Some(source) = current {
        let cleaned = redact_urls_in_error_text(&source.to_string());
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
        current = source.source();
    }
    parts.join(": ")
}

pub(crate) fn redact_urls_in_error_text(text: &str) -> String {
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
                && let Some(host) = parsed.host_str()
            {
                let host_only = match parsed.port() {
                    Some(port) => format!("{}://{host}:{port}/<redacted>", parsed.scheme()),
                    None => format!("{}://{host}/<redacted>", parsed.scheme()),
                };
                token.replacen(trimmed, &host_only, 1)
            } else {
                token.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns `true` when `url` targets a loopback host (`localhost`, `127.0.0.0/8`, `::1`).
pub(crate) fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_loopback_urls_and_rejects_public_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:8080/test"));
        assert!(is_loopback_url("http://localhost:9090/"));
        assert!(is_loopback_url("http://[::1]:7897/health"));
        assert!(!is_loopback_url("https://api.github.com/repos/a/b"));
        assert!(!is_loopback_url("not-a-url"));
    }

    #[test]
    fn builds_direct_and_proxied_outbound_clients() {
        let direct = build_outbound_client(
            OutboundHttpOptions::new("verve-test/1.0")
                .timeout(Duration::from_secs(5))
                .no_proxy(true),
        );
        assert!(direct.is_ok());

        let proxied = build_outbound_client(
            OutboundHttpOptions::new("verve-test/1.0")
                .timeout(Duration::from_secs(5))
                .proxy_url("http://127.0.0.1:7897"),
        );
        assert!(proxied.is_ok());
    }

    #[test]
    fn redact_urls_strips_credentials_paths_and_query_tokens() {
        let raw = "client error for (https://alice:s3cret@sub.example.com:8443/api/v1/subscribe?token=topsecret): connection reset";
        let redacted = redact_urls_in_error_text(raw);
        assert!(
            redacted.contains("https://sub.example.com:8443/<redacted>"),
            "host and port should be retained: {redacted}"
        );
        assert!(!redacted.contains("alice"), "{redacted}");
        assert!(!redacted.contains("s3cret"), "{redacted}");
        assert!(!redacted.contains("topsecret"), "{redacted}");
        assert!(redacted.contains("connection reset"), "{redacted}");
    }

    #[tokio::test]
    async fn proxy_fallback_retries_direct_when_kernel_proxy_returns_407() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake proxy");
        let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
        let proxy_task = tokio::spawn(async move {
            let (mut sock, _) = proxy_listener.accept().await.expect("accept proxy");
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(resp.as_bytes()).await.expect("write 407");
            let _ = sock.shutdown().await;
        });

        let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake origin");
        let origin_port = origin_listener.local_addr().expect("origin addr").port();
        let origin_task = tokio::spawn(async move {
            let (mut sock, _) = origin_listener.accept().await.expect("accept origin");
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            sock.write_all(resp.as_bytes()).await.expect("write 200");
            let _ = sock.shutdown().await;
        });

        let proxy_url = format!("http://127.0.0.1:{proxy_port}");
        let target_url = format!("http://127.0.0.1:{origin_port}/hello");
        let resp = send_get_with_proxy_fallback_inner(
            &target_url,
            "verve-test/1.0",
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(2)),
            &[],
            Some((proxy_url.as_str(), None)),
            false,
        )
        .await
        .expect("fallback should succeed via direct origin");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.text().await.expect("read body"), "ok");

        proxy_task.await.expect("proxy task");
        origin_task.await.expect("origin task");
    }
}
