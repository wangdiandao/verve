//! Sanitized local network interface snapshot collection for diagnostic bundles.
//!
//! On Windows, [`collect_network_interfaces`] queries the Win32 IP Helper API
//! (`GetAdaptersAddresses`) directly in-process without spawning external shell commands.
//! Hardware MAC addresses, raw adapter GUIDs, and DNS suffixes are intentionally omitted.

use serde::{Deserialize, Serialize};

/// Sanitized summary of a local network interface suitable for diagnostic bundles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInterfaceSummary {
    /// Human-readable interface name (for example `"Ethernet"`, `"Wi-Fi"`, or `"Verve"`).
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

/// Collects a sanitized snapshot of local network interfaces on this host.
///
/// Returns an empty list if interface enumeration is unsupported on the current platform
/// or if the OS reports no adapters.
pub fn collect_network_interfaces() -> Vec<NetworkInterfaceSummary> {
    let mut interfaces = platform::collect();
    sort_interfaces(&mut interfaces);
    interfaces
}

/// Sanitizes an OS-supplied adapter label by trimming whitespace, collapsing control characters,
/// and redacting bare Windows GUID strings (`{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`).
fn sanitize_label(raw: &str) -> String {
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
fn is_tun_like_interface(is_tunnel_type: bool, name: &str, description: &str) -> bool {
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

#[cfg(windows)]
mod platform {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    use super::{NetworkInterfaceSummary, is_tun_like_interface, sanitize_label};

    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    struct AlignedChunk([u8; 16]);

    pub(super) fn collect() -> Vec<NetworkInterfaceSummary> {
        const {
            assert!(
                std::mem::align_of::<IP_ADAPTER_ADDRESSES_LH>()
                    <= std::mem::align_of::<AlignedChunk>()
            );
        }

        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut buf_len: u32 = 16 * 1024;
        let mut storage: Vec<AlignedChunk> = Vec::new();

        for _attempt in 0..4 {
            let chunks = (buf_len as usize).div_ceil(std::mem::size_of::<AlignedChunk>());
            storage.resize(chunks.max(1), AlignedChunk([0u8; 16]));
            buf_len = (storage.len() * std::mem::size_of::<AlignedChunk>()) as u32;

            // SAFETY: `storage` is 16-byte aligned (sufficient for IP_ADAPTER_ADDRESSES_LH)
            // and `buf_len` accurately reflects its allocated byte capacity.
            let status = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC),
                    flags,
                    std::ptr::null(),
                    storage.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                    &mut buf_len,
                )
            };

            match status {
                ERROR_SUCCESS => {
                    return parse_adapter_list(storage.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>());
                }
                ERROR_BUFFER_OVERFLOW => continue,
                ERROR_NO_DATA => return Vec::new(),
                other => {
                    tracing::warn!(
                        error_code = other,
                        "GetAdaptersAddresses failed while collecting network interfaces"
                    );
                    return Vec::new();
                }
            }
        }

        tracing::warn!("GetAdaptersAddresses exceeded retry limit after buffer size changes");
        Vec::new()
    }

    fn parse_adapter_list(head: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<NetworkInterfaceSummary> {
        let mut out = Vec::new();
        let mut current = head;

        while !current.is_null() {
            // SAFETY: `current` points to a valid IP_ADAPTER_ADDRESSES_LH node owned by `storage`.
            let adapter = unsafe { &*current };

            let name = sanitize_label(&wide_ptr_to_string(adapter.FriendlyName));
            let description = sanitize_label(&wide_ptr_to_string(adapter.Description));
            let is_up = adapter.OperStatus == IfOperStatusUp;
            let is_loopback = adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK;
            let is_tunnel_type =
                adapter.IfType == IF_TYPE_TUNNEL || adapter.IfType == IF_TYPE_PROP_VIRTUAL;
            let is_tun_like =
                !is_loopback && is_tun_like_interface(is_tunnel_type, &name, &description);

            let mut ipv4_addrs = Vec::new();
            let mut ipv6_addrs = Vec::new();

            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                // SAFETY: `unicast` is a valid IP_ADAPTER_UNICAST_ADDRESS_LH node within `storage`.
                let addr = unsafe { &(*unicast).Address };
                if !addr.lpSockaddr.is_null() && addr.iSockaddrLength > 0 {
                    let sockaddr_len = addr.iSockaddrLength as usize;
                    // SAFETY: `lpSockaddr` is non-null with at least `iSockaddrLength` bytes.
                    let family = unsafe { (*addr.lpSockaddr).sa_family };
                    if family == AF_INET && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN>() {
                        // SAFETY: Family is AF_INET and buffer is large enough for SOCKADDR_IN.
                        let sin = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN>()) };
                        // SAFETY: Reading the 4-byte network-order representation of IN_ADDR.
                        let octets = unsafe {
                            let b = sin.sin_addr.S_un.S_un_b;
                            [b.s_b1, b.s_b2, b.s_b3, b.s_b4]
                        };
                        ipv4_addrs.push(Ipv4Addr::from(octets).to_string());
                    } else if family == AF_INET6
                        && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN6>()
                    {
                        // SAFETY: Family is AF_INET6 and buffer is large enough for SOCKADDR_IN6.
                        let sin6 = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN6>()) };
                        // SAFETY: Reading the 16-byte network-order representation of IN6_ADDR.
                        let bytes = unsafe { sin6.sin6_addr.u.Byte };
                        ipv6_addrs.push(Ipv6Addr::from(bytes).to_string());
                    }
                }
                // SAFETY: Advances to the next unicast address node in the linked list.
                unicast = unsafe { (*unicast).Next };
            }

            out.push(NetworkInterfaceSummary {
                name,
                description,
                ipv4_addrs,
                ipv6_addrs,
                is_up,
                is_loopback,
                is_tun_like,
            });

            current = adapter.Next;
        }

        out
    }

    fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        // SAFETY: Win32 FriendlyName / Description pointers are NUL-terminated UTF-16 strings.
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            String::from_utf16_lossy(slice)
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::NetworkInterfaceSummary;

    pub(super) fn collect() -> Vec<NetworkInterfaceSummary> {
        Vec::new()
    }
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

    #[cfg(windows)]
    #[test]
    fn windows_collect_network_interfaces_returns_non_empty_sanitized_snapshot() {
        let interfaces = collect_network_interfaces();
        assert!(
            !interfaces.is_empty(),
            "expected at least one local network interface on Windows"
        );

        let has_loopback = interfaces
            .iter()
            .any(|iface| iface.is_loopback && iface.ipv4_addrs.iter().any(|ip| ip == "127.0.0.1"));
        assert!(
            has_loopback,
            "expected Windows loopback interface with 127.0.0.1 in snapshot: {interfaces:?}"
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
}
