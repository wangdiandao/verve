//! Shared TUN physical-interface + real-IP DNS direct-bypass helpers.
//!
//! When TUN (`auto-route` / `strict-route` + `fake-ip`) is active, `.no_proxy()` alone still
//! enters the virtual tunnel and routes through proxy rules. Binding direct outbound sockets to a
//! physical non-TUN interface IP and resolving real (non-Fake-IP) addresses via the running
//! kernel's `/dns/query` keeps direct subscription fetches, update checks/downloads, and other
//! outbound transfers genuinely direct.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use verve_kernel::{DnsQueryResult, ProxyKernel};

/// Default connect timeout cap applied when binding sockets to a physical non-TUN interface.
pub(crate) const DIRECT_BYPASS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Asynchronous real-IP DNS lookup callback `(host, want_ipv6) -> Vec<IpAddr>` used by
/// [`DirectBypass`] to resolve hostnames outside TUN Fake-IP interception.
pub type DirectDnsLookup =
    Arc<dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Vec<IpAddr>> + Send>> + Send + Sync>;

/// Physical-interface + real-IP DNS bypass applied to direct outbound requests while TUN is active.
///
/// When TUN (`auto-route` / `strict-route` + `fake-ip`) is running, `.no_proxy()` alone still
/// enters the virtual tunnel and routes through the active proxy rules. Binding outbound sockets to
/// a non-TUN physical interface IP and resolving real (non-Fake-IP) addresses via the running
/// kernel's `/dns/query` keeps direct fetches genuinely direct.
#[derive(Clone)]
pub struct DirectBypass {
    /// Primary physical non-TUN local IP address to bind direct outbound sockets to.
    pub local_addr: IpAddr,
    /// Optional alternate-family physical local IP (for example IPv6 on a dual-stack host)
    /// tried if the primary family cannot resolve or reach an IPv6-only/IPv4-only endpoint.
    pub fallback_local_addr: Option<IpAddr>,
    dns_lookup: Option<DirectDnsLookup>,
}

impl DirectBypass {
    /// Creates a [`DirectBypass`] bound to `local_addr` using filtered OS DNS resolution.
    pub fn new(local_addr: IpAddr) -> Self {
        Self {
            local_addr,
            fallback_local_addr: None,
            dns_lookup: None,
        }
    }

    /// Creates a [`DirectBypass`] bound to `local_addr` backed by an explicit real-IP DNS lookup.
    pub fn with_dns_lookup(local_addr: IpAddr, dns_lookup: DirectDnsLookup) -> Self {
        Self {
            local_addr,
            fallback_local_addr: None,
            dns_lookup: Some(dns_lookup),
        }
    }

    /// Attaches an alternate-family physical local IP (ignoring same-family duplicates).
    pub fn with_fallback_local_addr(mut self, fallback: Option<IpAddr>) -> Self {
        self.fallback_local_addr =
            fallback.filter(|addr| addr.is_ipv6() != self.local_addr.is_ipv6());
        self
    }

    /// Returns `true` when an explicit real-IP DNS lookup callback is attached.
    pub fn has_dns_lookup(&self) -> bool {
        self.dns_lookup.is_some()
    }

    /// Returns a cloned [`DirectBypass`] targeting `local_addr` without a further fallback.
    pub(crate) fn with_primary_addr(&self, local_addr: IpAddr) -> Self {
        Self {
            local_addr,
            fallback_local_addr: None,
            dns_lookup: self.dns_lookup.clone(),
        }
    }

    /// Returns `true` when this bypass's primary `local_addr` should be applied to `url`.
    pub(crate) fn applies_to_url(&self, url: &str) -> bool {
        should_apply_direct_bypass(url, self.local_addr)
    }

    /// Returns an alternate-family [`DirectBypass`] when `fallback_local_addr` applies to `url`.
    pub(crate) fn fallback_for_url(&self, url: &str) -> Option<Self> {
        self.fallback_local_addr
            .filter(|&addr| should_apply_direct_bypass(url, addr))
            .map(|addr| self.with_primary_addr(addr))
    }

    /// Configures `builder` with this bypass's physical `local_address`, connect timeout cap, and
    /// real-IP [`DirectBypassResolver`].
    pub(crate) fn apply_to_client_builder(
        &self,
        builder: reqwest::ClientBuilder,
        connect_timeout: Option<Duration>,
    ) -> reqwest::ClientBuilder {
        let effective_connect_timeout = connect_timeout
            .map(|t| t.min(DIRECT_BYPASS_CONNECT_TIMEOUT))
            .unwrap_or(DIRECT_BYPASS_CONNECT_TIMEOUT);
        builder
            .connect_timeout(effective_connect_timeout)
            .local_address(self.local_addr)
            .dns_resolver(Arc::new(DirectBypassResolver {
                want_ipv6: self.local_addr.is_ipv6(),
                dns_lookup: self.dns_lookup.clone(),
            }))
    }
}

impl std::fmt::Debug for DirectBypass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectBypass")
            .field("local_addr", &self.local_addr)
            .field("fallback_local_addr", &self.fallback_local_addr)
            .field("has_dns_lookup", &self.dns_lookup.is_some())
            .finish()
    }
}

impl PartialEq for DirectBypass {
    fn eq(&self, other: &Self) -> bool {
        self.local_addr == other.local_addr
            && self.fallback_local_addr == other.fallback_local_addr
            && self.dns_lookup.is_some() == other.dns_lookup.is_some()
    }
}

impl Eq for DirectBypass {}

/// Custom `reqwest` DNS resolver that resolves real (non-Fake-IP) addresses via the running
/// kernel's upstream DNS before falling back to filtered OS resolution.
pub(crate) struct DirectBypassResolver {
    want_ipv6: bool,
    dns_lookup: Option<DirectDnsLookup>,
}

impl reqwest::dns::Resolve for DirectBypassResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        let want_ipv6 = self.want_ipv6;
        let dns_lookup = self.dns_lookup.clone();
        Box::pin(async move {
            if let Some(lookup) = dns_lookup {
                let resolved: Vec<SocketAddr> = lookup(host.clone(), want_ipv6)
                    .await
                    .into_iter()
                    .filter(|ip| is_usable_direct_target_ip(*ip, want_ipv6))
                    .map(|ip| SocketAddr::new(ip, 0))
                    .collect();
                if !resolved.is_empty() {
                    let addrs: reqwest::dns::Addrs = Box::new(resolved.into_iter());
                    return Ok(addrs);
                }
            }

            let system_addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| is_usable_direct_target_ip(addr.ip(), want_ipv6))
                .collect();
            if !system_addrs.is_empty() {
                let addrs: reqwest::dns::Addrs = Box::new(system_addrs.into_iter());
                return Ok(addrs);
            }

            Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                format!(
                    "no real {} address resolved for `{host}` while bypassing TUN",
                    if want_ipv6 { "IPv6" } else { "IPv4" }
                ),
            )) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

/// Builds a [`DirectDnsLookup`] backed by `kernel.query_dns` for resolving real (non-Fake-IP)
/// hosts while TUN is active.
pub(crate) fn make_kernel_dns_lookup<K: ProxyKernel>(kernel: Arc<K>) -> DirectDnsLookup {
    Arc::new(move |host: String, want_ipv6: bool| {
        let kernel = Arc::clone(&kernel);
        Box::pin(async move {
            let record_type = if want_ipv6 { "AAAA" } else { "A" };
            match tokio::time::timeout(Duration::from_secs(5), kernel.query_dns(&host, record_type))
                .await
            {
                Ok(Ok(result)) => extract_dns_ips(&result, want_ipv6),
                Ok(Err(err)) => {
                    tracing::debug!(
                        %host,
                        record_type,
                        error = %err,
                        "kernel DNS lookup failed while bypassing TUN for direct fetch"
                    );
                    Vec::new()
                }
                Err(_) => {
                    tracing::debug!(
                        %host,
                        record_type,
                        "kernel DNS lookup timed out while bypassing TUN for direct fetch"
                    );
                    Vec::new()
                }
            }
        })
    })
}

/// Discovers physical non-TUN outbound interface addresses and constructs a [`DirectBypass`]
/// with optional dual-stack fallback and kernel real-IP DNS resolution.
///
/// Blocking OS adapter enumeration: call from `spawn_blocking` when on an async executor.
pub(crate) fn discover_direct_bypass(dns_lookup: Option<DirectDnsLookup>) -> Option<DirectBypass> {
    let addrs = verve_sys::discover_physical_outbound_addrs();
    addrs.preferred().map(|local_addr| {
        let fallback = match local_addr {
            IpAddr::V4(_) => addrs.ipv6.map(IpAddr::V6),
            IpAddr::V6(_) => addrs.ipv4.map(IpAddr::V4),
        };
        let bypass = match dns_lookup {
            Some(lookup) => DirectBypass::with_dns_lookup(local_addr, lookup),
            None => DirectBypass::new(local_addr),
        };
        bypass.with_fallback_local_addr(fallback)
    })
}

/// Resolves a physical-interface [`DirectBypass`] asynchronously via `spawn_blocking` when TUN is
/// active (`dns_lookup.is_some()`).
pub(crate) async fn discover_direct_bypass_async(
    dns_lookup: Option<DirectDnsLookup>,
) -> Option<DirectBypass> {
    let dns_lookup = dns_lookup?;
    tokio::task::spawn_blocking(move || discover_direct_bypass(Some(dns_lookup)))
        .await
        .ok()
        .flatten()
}

/// Extracts real (non-Fake-IP) IPv4 or IPv6 addresses from a kernel [`DnsQueryResult`].
pub(crate) fn extract_dns_ips(result: &DnsQueryResult, want_ipv6: bool) -> Vec<IpAddr> {
    if result.status != 0 {
        return Vec::new();
    }
    let expected_type = if want_ipv6 { 28 } else { 1 };
    let mut out = Vec::new();
    for answer in &result.answers {
        if answer.record_type != expected_type {
            continue;
        }
        let Ok(ip) = answer.data.trim().parse::<IpAddr>() else {
            continue;
        };
        if is_usable_direct_target_ip(ip, want_ipv6) && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// Returns `true` when `ip` belongs to standard Clash/Mihomo Fake-IP ranges (`198.18.0.0/15`,
/// `2001:2::/48`, or `fc00::/18`).
pub(crate) fn is_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0)
                || (s[0] == 0xfc00 && (s[1] & 0xc000) == 0)
        }
    }
}

pub(crate) fn is_usable_direct_target_ip(ip: IpAddr, want_ipv6: bool) -> bool {
    ip.is_ipv6() == want_ipv6 && !ip.is_unspecified() && !is_fake_ip(ip)
}

pub(crate) fn should_apply_direct_bypass(url: &str, local_addr: IpAddr) -> bool {
    if crate::http::is_loopback_url(url) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        return ip.is_ipv6() == local_addr.is_ipv6() && !ip.is_loopback() && !is_fake_ip(ip);
    }
    true
}
