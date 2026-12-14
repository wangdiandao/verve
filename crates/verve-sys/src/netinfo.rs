//! Sanitized local network interface snapshot collection for diagnostic bundles.
//!
//! - On Windows, queries `GetAdaptersAddresses` in-process without spawning shell commands.
//! - On macOS and Linux, queries POSIX `getifaddrs` (`AF_INET`/`AF_INET6`, `IFF_UP`/`IFF_LOOPBACK`).
//!
//! Hardware MAC addresses, raw adapter GUIDs, and DNS suffixes are intentionally omitted.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::SysError;

/// Summary of live OS TCP table entries overlapping a candidate local bind port.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TcpPortUsage {
    /// Whether at least one active TCP `LISTEN` socket overlaps the candidate address and port.
    pub has_listener: bool,
    /// Number of non-listening closing/draining TCP endpoints (`TIME_WAIT`, `FIN_WAIT_1`,
    /// `FIN_WAIT_2`, `CLOSE_WAIT`, `CLOSING`, `LAST_ACK`, `DELETE_TCB`) overlapping the
    /// candidate local address and port.
    pub residual_closing_count: usize,
}

/// Sanitized summary of a local network interface suitable for diagnostic bundles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInterfaceSummary {
    /// Human-readable interface name (for example `"Ethernet"`, `"Wi-Fi"`, or `"utun0"`).
    pub name: String,
    /// Adapter description reported by the OS (for example `"Wintun Userspace Tunnel"`).
    pub description: String,
    /// Assigned IPv4 unicast addresses in standard dotted-quad notation.
    pub ipv4_addrs: Vec<String>,
    /// Assigned IPv6 unicast addresses in standard RFC 5952 notation (without scope IDs).
    pub ipv6_addrs: Vec<String>,
    /// Whether the interface operational status is currently up.
    pub is_up: bool,
    /// Whether the interface is a loopback adapter.
    pub is_loopback: bool,
    /// Whether the interface appears to be a TUN, TAP, or virtual tunnel adapter.
    pub is_tun_like: bool,
}

/// Local source IP addresses belonging to the primary non-TUN physical outbound interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhysicalOutboundAddrs {
    /// Usable unicast IPv4 address of the highest-priority physical interface with an IPv4 default gateway.
    pub ipv4: Option<Ipv4Addr>,
    /// Global-unicast IPv6 address of the highest-priority physical interface with an IPv6 default gateway.
    pub ipv6: Option<Ipv6Addr>,
}

impl PhysicalOutboundAddrs {
    /// Preferred local bind address: IPv4 when available, otherwise IPv6.
    pub fn preferred(self) -> Option<IpAddr> {
        self.ipv4
            .map(IpAddr::V4)
            .or_else(|| self.ipv6.map(IpAddr::V6))
    }
}

/// Candidate physical adapter metadata used to pick the best non-TUN outbound source IP.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PhysicalOutboundCandidate {
    pub(crate) ipv4_metric: u32,
    pub(crate) ipv4: Option<Ipv4Addr>,
    pub(crate) ipv6_metric: u32,
    pub(crate) ipv6: Option<Ipv6Addr>,
}

/// Collects a sanitized snapshot of local network interfaces on this host.
pub fn collect_network_interfaces() -> Vec<NetworkInterfaceSummary> {
    let mut interfaces = crate::platform::netinfo::collect();
    sort_interfaces(&mut interfaces);
    interfaces
}

/// Discovers the local source IP(s) of the primary physical (non-loopback, non-TUN) interface
/// with an active default gateway, suitable for binding direct sockets to bypass an active TUN
/// default route.
///
/// - **Windows**: inspects active non-TUN adapters via `GetAdaptersAddresses` with
///   `GAA_FLAG_INCLUDE_GATEWAYS` and picks the lowest-metric interface carrying a default gateway.
/// - **macOS / Linux**: returns [`PhysicalOutboundAddrs::default()`] (source-IP binding alone does
///   not bypass policy-routed Linux/macOS TUN interfaces without interface-scoped socket options).
pub fn discover_physical_outbound_addrs() -> PhysicalOutboundAddrs {
    crate::platform::netinfo::discover_physical_outbound_addrs()
}

/// Flushes the operating system DNS resolver cache.
///
/// Useful after toggling system proxy / TUN mode or recovering from sleep/network transitions so
/// stale Fake-IP or direct DNS entries are evicted promptly:
/// - **Windows**: dynamically calls `DnsFlushResolverCache` in `dnsapi.dll` (loaded from System32),
///   falling back to hidden `ipconfig /flushdns` (`CREATE_NO_WINDOW`) if needed.
/// - **macOS**: best-effort `dscacheutil -flushcache` (plus `killall -HUP mDNSResponder` when permitted).
/// - **Linux**: best-effort `resolvectl flush-caches` (falling back to `systemd-resolve --flush-caches`).
pub fn flush_dns_cache() -> Result<(), SysError> {
    crate::platform::netinfo::flush_dns_cache()
}

/// Inspects the OS TCP table for active listeners and residual closing connections overlapping
/// `port` (with loopback-only vs wildcard semantics determined by `allow_lan`).
///
/// - **Windows**: queries `GetExtendedTcpTable` (`AF_INET` and `AF_INET6`) in-process without
///   spawning shell utilities.
/// - **macOS / Linux**: returns `Ok(None)` because Unix `bind` does not raise cross-account
///   `WSAEACCES` on residual `TIME_WAIT` / `FIN_WAIT_2` sockets.
pub fn inspect_tcp_port_usage(
    port: u16,
    allow_lan: bool,
) -> Result<Option<TcpPortUsage>, SysError> {
    crate::platform::netinfo::inspect_tcp_port_usage(port, allow_lan)
}

/// Returns `true` when `ip` lies in the RFC 2544 benchmarking range (`198.18.0.0/15`), which
/// Mihomo and Clash use for IPv4 Fake-IP pools.
#[cfg(any(windows, test))]
pub(crate) fn is_fake_ip_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

/// Returns `true` when `ip` lies in the RFC 5180 benchmarking range (`2001:2::/48`), which Mihomo
/// uses as its default IPv6 Fake-IP pool.
#[cfg(any(windows, test))]
pub(crate) fn is_fake_ip_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0
}

/// Returns `true` when `ip` is a usable non-loopback, non-link-local, non-Fake-IP IPv4 address
/// suitable for binding an outbound physical socket.
#[cfg(any(windows, test))]
pub(crate) fn is_usable_physical_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !is_fake_ip_v4(ip)
}

/// Returns `true` when `ip` is a global-unicast, non-Fake-IP IPv6 address suitable for binding an
/// outbound physical socket.
#[cfg(any(windows, test))]
pub(crate) fn is_usable_physical_ipv6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !is_link_local
        && !is_unique_local
        && !is_fake_ip_v6(ip)
}

/// Selects the lowest-metric usable IPv4 and IPv6 addresses across physical adapter candidates.
#[cfg(any(windows, test))]
pub(crate) fn select_physical_outbound_addrs(
    candidates: impl IntoIterator<Item = PhysicalOutboundCandidate>,
) -> PhysicalOutboundAddrs {
    let mut best_v4: Option<(u32, Ipv4Addr)> = None;
    let mut best_v6: Option<(u32, Ipv6Addr)> = None;

    for candidate in candidates {
        if let Some(ip) = candidate.ipv4.filter(|&ip| is_usable_physical_ipv4(ip))
            && best_v4.is_none_or(|(metric, _)| candidate.ipv4_metric < metric)
        {
            best_v4 = Some((candidate.ipv4_metric, ip));
        }
        if let Some(ip) = candidate.ipv6.filter(|&ip| is_usable_physical_ipv6(ip))
            && best_v6.is_none_or(|(metric, _)| candidate.ipv6_metric < metric)
        {
            best_v6 = Some((candidate.ipv6_metric, ip));
        }
    }

    PhysicalOutboundAddrs {
        ipv4: best_v4.map(|(_, ip)| ip),
        ipv6: best_v6.map(|(_, ip)| ip),
    }
}

/// Returns `true` when an IPv4 local address overlaps a bind target on `127.0.0.1` (`!allow_lan`)
/// or `0.0.0.0` (`allow_lan`).
#[cfg(any(windows, test))]
pub(crate) fn ipv4_overlaps_bind_target(addr: Ipv4Addr, allow_lan: bool) -> bool {
    allow_lan || addr.is_unspecified() || addr == Ipv4Addr::LOCALHOST
}

/// Returns `true` when an IPv6 local address can overlap an IPv4 bind target via dual-stack
/// wildcard (`::`) or IPv4-mapped IPv6 (`::ffff:a.b.c.d`) sockets.
#[cfg(any(windows, test))]
pub(crate) fn ipv6_overlaps_ipv4_bind_target(addr: Ipv6Addr, allow_lan: bool) -> bool {
    addr.is_unspecified()
        || addr
            .to_ipv4_mapped()
            .is_some_and(|v4| ipv4_overlaps_bind_target(v4, allow_lan))
}

/// Sanitizes an OS-supplied adapter label by trimming whitespace, collapsing control characters,
/// and redacting bare Windows GUID strings (`{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`).
pub(crate) fn sanitize_label(raw: &str) -> String {
    let collapsed: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = collapsed.trim();
    if looks_like_guid(trimmed) {
        "<adapter>".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn looks_like_guid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 38 || bytes[0] != b'{' || bytes[37] != b'}' {
        return false;
    }
    for (idx, &b) in bytes[1..37].iter().enumerate() {
        let is_dash = matches!(idx, 8 | 13 | 18 | 23);
        if is_dash {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Determines whether an interface represents a TUN, TAP, or virtual VPN tunnel adapter.
pub(crate) fn is_tun_like_interface(is_tunnel_type: bool, name: &str, description: &str) -> bool {
    if is_tunnel_type {
        return true;
    }

    for text in [name, description] {
        let lower = text.to_ascii_lowercase();
        const SUBSTRINGS: [&str; 12] = [
            "wintun",
            "wireguard",
            "utun",
            "openvpn",
            "tailscale",
            "zerotier",
            "sing-tun",
            "mihomo",
            "clash",
            "tap-windows",
            "wintap",
            "verve",
        ];
        if SUBSTRINGS.iter().any(|needle| lower.contains(needle)) {
            return true;
        }

        for token in lower.split(|ch: char| !ch.is_ascii_alphanumeric()) {
            if matches!(token, "tun" | "tap" | "vpn" | "wg")
                || has_numbered_prefix(token, "tun")
                || has_numbered_prefix(token, "tap")
                || has_numbered_prefix(token, "wg")
            {
                return true;
            }
        }
    }

    false
}

fn has_numbered_prefix(token: &str, prefix: &str) -> bool {
    token
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn sort_interfaces(interfaces: &mut [NetworkInterfaceSummary]) {
    for iface in interfaces.iter_mut() {
        iface.ipv4_addrs.sort();
        iface.ipv4_addrs.dedup();
        iface.ipv6_addrs.sort();
        iface.ipv6_addrs.dedup();
    }

    interfaces.sort_by(|a, b| {
        (!a.is_up, a.is_loopback)
            .cmp(&(!b.is_up, b.is_loopback))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| {
                a.description
                    .to_ascii_lowercase()
                    .cmp(&b.description.to_ascii_lowercase())
            })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tun_like_detection_matches_virtual_tunnels_without_false_positives() {
        assert!(is_tun_like_interface(true, "Virtual Adapter", "Generic"));
        assert!(is_tun_like_interface(
            false,
            "Meta",
            "Wintun Userspace Tunnel"
        ));
        assert!(is_tun_like_interface(false, "utun3", ""));
        assert!(is_tun_like_interface(false, "tun0", "Linux TUN"));
        assert!(is_tun_like_interface(false, "wg0", "WireGuard Tunnel"));
        assert!(is_tun_like_interface(
            false,
            "Ethernet 2",
            "TAP-Windows Adapter V9"
        ));
        assert!(is_tun_like_interface(
            false,
            "Tailscale",
            "Tailscale Tunnel"
        ));

        assert!(!is_tun_like_interface(
            false,
            "Wi-Fi",
            "Intel(R) Wi-Fi 6 AX201 160MHz"
        ));
        assert!(!is_tun_like_interface(
            false,
            "Ethernet",
            "Realtek PCIe GbE Family Controller"
        ));
        assert!(!is_tun_like_interface(
            false,
            "Fortune LAN",
            "Software Loopback Interface 1"
        ));
    }

    #[test]
    fn sanitize_label_collapses_control_chars_and_redacts_guids() {
        assert_eq!(sanitize_label("  Wi-Fi\t\r\n "), "Wi-Fi");
        assert_eq!(
            sanitize_label("{12345678-9ABC-DEF0-1234-56789ABCDEF0}"),
            "<adapter>"
        );
        assert_eq!(sanitize_label("Ethernet 1"), "Ethernet 1");
    }

    #[test]
    fn sort_interfaces_orders_active_non_loopback_first_and_dedups_addrs() {
        let mut items = vec![
            NetworkInterfaceSummary {
                name: "Loopback".into(),
                description: "Loopback".into(),
                ipv4_addrs: vec!["127.0.0.1".into(), "127.0.0.1".into()],
                ipv6_addrs: vec!["::1".into()],
                is_up: true,
                is_loopback: true,
                is_tun_like: false,
            },
            NetworkInterfaceSummary {
                name: "Offline".into(),
                description: "Down".into(),
                ipv4_addrs: vec![],
                ipv6_addrs: vec![],
                is_up: false,
                is_loopback: false,
                is_tun_like: false,
            },
            NetworkInterfaceSummary {
                name: "Wi-Fi".into(),
                description: "Intel Wi-Fi".into(),
                ipv4_addrs: vec!["192.168.1.20".into(), "192.168.1.10".into()],
                ipv6_addrs: vec![],
                is_up: true,
                is_loopback: false,
                is_tun_like: false,
            },
        ];

        sort_interfaces(&mut items);

        assert_eq!(items[0].name, "Wi-Fi");
        assert_eq!(items[0].ipv4_addrs, vec!["192.168.1.10", "192.168.1.20"]);
        assert_eq!(items[1].name, "Loopback");
        assert_eq!(items[1].ipv4_addrs, vec!["127.0.0.1"]);
        assert_eq!(items[2].name, "Offline");
    }

    #[test]
    fn collect_network_interfaces_returns_non_empty_sanitized_snapshot() {
        let interfaces = collect_network_interfaces();
        assert!(
            !interfaces.is_empty(),
            "expected at least one local network interface"
        );

        let has_loopback = interfaces
            .iter()
            .any(|iface| iface.is_loopback && iface.ipv4_addrs.iter().any(|ip| ip == "127.0.0.1"));
        assert!(
            has_loopback,
            "expected loopback interface with 127.0.0.1 in snapshot: {interfaces:?}"
        );

        for iface in &interfaces {
            assert!(
                !looks_like_guid(&iface.name),
                "adapter name should not expose raw GUID: {}",
                iface.name
            );
            for ip in &iface.ipv4_addrs {
                assert!(
                    ip.parse::<std::net::Ipv4Addr>().is_ok(),
                    "invalid IPv4 address: {ip}"
                );
            }
            for ip in &iface.ipv6_addrs {
                assert!(
                    ip.parse::<std::net::Ipv6Addr>().is_ok(),
                    "invalid IPv6 address: {ip}"
                );
            }
        }
    }

    #[test]
    fn flush_dns_cache_smoke_test_succeeds() {
        flush_dns_cache().expect("OS DNS cache flush should succeed");
    }

    #[test]
    fn bind_target_overlap_matches_loopback_wildcard_and_ipv4_mapped_addresses() {
        assert!(ipv4_overlaps_bind_target(Ipv4Addr::LOCALHOST, false));
        assert!(ipv4_overlaps_bind_target(Ipv4Addr::UNSPECIFIED, false));
        assert!(!ipv4_overlaps_bind_target(
            Ipv4Addr::new(192, 168, 1, 10),
            false
        ));
        assert!(ipv4_overlaps_bind_target(
            Ipv4Addr::new(192, 168, 1, 10),
            true
        ));

        assert!(ipv6_overlaps_ipv4_bind_target(Ipv6Addr::UNSPECIFIED, false));
        assert!(!ipv6_overlaps_ipv4_bind_target(Ipv6Addr::LOCALHOST, false));
        assert!(!ipv6_overlaps_ipv4_bind_target(Ipv6Addr::LOCALHOST, true));
        assert!(ipv6_overlaps_ipv4_bind_target(
            Ipv4Addr::LOCALHOST.to_ipv6_mapped(),
            false
        ));
        assert!(!ipv6_overlaps_ipv4_bind_target(
            Ipv4Addr::new(192, 168, 1, 10).to_ipv6_mapped(),
            false
        ));
        assert!(ipv6_overlaps_ipv4_bind_target(
            Ipv4Addr::new(192, 168, 1, 10).to_ipv6_mapped(),
            true
        ));
    }

    #[cfg(windows)]
    #[test]
    fn inspect_tcp_port_usage_detects_active_listeners_and_free_ports() {
        use std::net::TcpListener;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let while_bound = inspect_tcp_port_usage(port, false)
            .expect("inspect tcp table")
            .expect("windows returns Some(TcpPortUsage)");
        assert!(
            while_bound.has_listener,
            "active loopback listener on {port} must be detected: {while_bound:?}"
        );

        let while_bound_lan = inspect_tcp_port_usage(port, true)
            .expect("inspect tcp table")
            .expect("windows returns Some(TcpPortUsage)");
        assert!(
            while_bound_lan.has_listener,
            "loopback listener on {port} must also conflict with wildcard bind: {while_bound_lan:?}"
        );

        drop(listener);

        let after_drop = inspect_tcp_port_usage(port, false)
            .expect("inspect tcp table")
            .expect("windows returns Some(TcpPortUsage)");
        assert!(
            !after_drop.has_listener,
            "dropped listener on {port} must no longer report active LISTEN: {after_drop:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn inspect_tcp_port_usage_detects_residual_time_wait_after_active_close() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect loopback");
        let (mut server, _) = listener.accept().expect("accept loopback");

        client.write_all(b"ping").expect("write");
        let mut buf = [0u8; 4];
        server.read_exact(&mut buf).expect("read");

        // Server initiates active close first so the local port enters TIME_WAIT on Windows.
        drop(server);
        drop(listener);
        let mut eof_buf = [0u8; 1];
        let _ = client.read(&mut eof_buf);
        drop(client);

        let usage = inspect_tcp_port_usage(port, false)
            .expect("inspect tcp table")
            .expect("windows returns Some(TcpPortUsage)");
        assert!(
            !usage.has_listener,
            "stopped listener must not report LISTEN: {usage:?}"
        );
        assert!(
            usage.residual_closing_count >= 1,
            "actively closed loopback server connection on {port} should leave TIME_WAIT/closing state: {usage:?}"
        );
    }

    #[test]
    fn select_physical_outbound_addrs_prefers_lowest_metric_and_rejects_unusable_ips() {
        let selected = select_physical_outbound_addrs([
            PhysicalOutboundCandidate {
                ipv4_metric: 50,
                ipv4: Some(Ipv4Addr::new(192, 168, 1, 20)),
                ipv6_metric: 50,
                ipv6: Some("fe80::1".parse().unwrap()),
            },
            PhysicalOutboundCandidate {
                ipv4_metric: 10,
                ipv4: Some(Ipv4Addr::new(198, 18, 0, 1)),
                ipv6_metric: 10,
                ipv6: Some("2001:2::1".parse().unwrap()),
            },
            PhysicalOutboundCandidate {
                ipv4_metric: 25,
                ipv4: Some(Ipv4Addr::new(10, 18, 172, 140)),
                ipv6_metric: 25,
                ipv6: Some("240e:3b7:1234::1".parse().unwrap()),
            },
            PhysicalOutboundCandidate {
                ipv4_metric: 5,
                ipv4: Some(Ipv4Addr::new(169, 254, 1, 1)),
                ipv6_metric: 5,
                ipv6: Some("fd00::1".parse().unwrap()),
            },
        ]);

        assert_eq!(selected.ipv4, Some(Ipv4Addr::new(10, 18, 172, 140)));
        assert_eq!(selected.ipv6, Some("240e:3b7:1234::1".parse().unwrap()));
        assert_eq!(
            selected.preferred(),
            Some(IpAddr::V4(Ipv4Addr::new(10, 18, 172, 140)))
        );
    }

    #[cfg(windows)]
    #[test]
    fn discover_physical_outbound_addrs_never_returns_tun_or_loopback() {
        let addrs = discover_physical_outbound_addrs();
        if let Some(v4) = addrs.ipv4 {
            assert!(is_usable_physical_ipv4(v4), "unexpected ipv4: {v4}");
        }
        if let Some(v6) = addrs.ipv6 {
            assert!(is_usable_physical_ipv6(v6), "unexpected ipv6: {v6}");
        }
    }
}
