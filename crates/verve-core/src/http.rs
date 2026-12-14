//! Shared outbound HTTP client builder, proxy/direct fallback helpers, and bounded response
//! readers used across subscription fetching, geo database downloads, update checks, and exit IP
//! lookups.

use std::net::IpAddr;
use std::time::Duration;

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

    if is_loopback_url(url) {
        return send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(true)).await;
    }

    let mut first_err: Option<reqwest::Error> = None;

    if let Some((proxy_url, proxy_auth)) = kernel_proxy {
        match send_with_opts(
            OutboundHttpOptions::new(user_agent)
                .proxy_url(proxy_url)
                .proxy_auth(proxy_auth),
        )
        .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) => {
                tracing::debug!(
                    url,
                    proxy_url,
                    error = %err,
                    "outbound HTTP request via local kernel proxy failed; falling back to OS proxy"
                );
                first_err = Some(err);
            }
        }
    }

    match send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(false)).await {
        Ok(resp) => Ok(resp),
        Err(os_err) => {
            tracing::debug!(
                url,
                error = %os_err,
                "outbound HTTP request via OS proxy failed; retrying direct without proxy"
            );
            let primary_err = first_err.unwrap_or(os_err);
            send_with_opts(OutboundHttpOptions::new(user_agent).no_proxy(true))
                .await
                .or(Err(primary_err))
        }
    }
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
}
