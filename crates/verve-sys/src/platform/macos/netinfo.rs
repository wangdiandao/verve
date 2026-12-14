//! macOS local network interface collection via POSIX `getifaddrs`.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::net::{Ipv4Addr, Ipv6Addr};

use crate::netinfo::{NetworkInterfaceSummary, is_tun_like_interface, sanitize_label};

pub(crate) fn collect() -> Vec<NetworkInterfaceSummary> {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` allocates a linked list of interface addresses owned until `freeifaddrs`.
    if unsafe { libc::getifaddrs(&raw mut ifap) } != 0 || ifap.is_null() {
        return Vec::new();
    }

    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `getifaddrs`.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }
    let _guard = IfAddrsGuard(ifap);

    let mut by_name: BTreeMap<String, NetworkInterfaceSummary> = BTreeMap::new();
    let mut current = ifap;

    while !current.is_null() {
        // SAFETY: `current` points to a valid `libc::ifaddrs` node inside the `getifaddrs` list.
        let ifa = unsafe { &*current };
        if !ifa.ifa_name.is_null() {
            // SAFETY: `ifa_name` is a NUL-terminated C string.
            let raw_name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            let name = sanitize_label(&raw_name);
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0;
            let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
            let is_tun_like = !is_loopback && is_tun_like_interface(false, &name, "");

            let entry = by_name
                .entry(name.clone())
                .or_insert_with(|| NetworkInterfaceSummary {
                    name,
                    description: String::new(),
                    ipv4_addrs: Vec::new(),
                    ipv6_addrs: Vec::new(),
                    is_up,
                    is_loopback,
                    is_tun_like,
                });
            entry.is_up |= is_up;
            entry.is_loopback |= is_loopback;
            entry.is_tun_like |= is_tun_like;

            if !ifa.ifa_addr.is_null() {
                // SAFETY: `ifa_addr` is a non-null `sockaddr` pointer.
                let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
                if family == libc::AF_INET {
                    // SAFETY: `sa_family == AF_INET` guarantees a `sockaddr_in` payload.
                    let sin = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    entry.ipv4_addrs.push(ip.to_string());
                } else if family == libc::AF_INET6 {
                    // SAFETY: `sa_family == AF_INET6` guarantees a `sockaddr_in6` payload.
                    let sin6 = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in6>()) };
                    let mut octets = sin6.sin6_addr.s6_addr;
                    // On macOS/BSD, link-local IPv6 addresses embed the KAME scope ID in bytes 2..4.
                    if octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80 {
                        octets[2] = 0;
                        octets[3] = 0;
                    }
                    entry.ipv6_addrs.push(Ipv6Addr::from(octets).to_string());
                }
            }
        }
        current = ifa.ifa_next;
    }

    by_name.into_values().collect()
}

/// Best-effort macOS DNS cache flush via `dscacheutil -flushcache` (and optional `mDNSResponder` HUP).
pub(crate) fn flush_dns_cache() -> Result<(), crate::SysError> {
    use std::process::{Command, Stdio};

    let status = Command::new("dscacheutil")
        .arg("-flushcache")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // Best-effort signal to mDNSResponder; ignore errors when unprivileged.
    let _ = Command::new("killall")
        .args(["-HUP", "mDNSResponder"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => {
            tracing::debug!(status = %s, "dscacheutil -flushcache returned non-zero status");
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(crate::SysError::Io(err)),
    }
}

pub(crate) fn discover_physical_outbound_addrs() -> crate::netinfo::PhysicalOutboundAddrs {
    crate::netinfo::PhysicalOutboundAddrs::default()
}

pub(crate) fn inspect_tcp_port_usage(
    _port: u16,
    _allow_lan: bool,
) -> Result<Option<crate::netinfo::TcpPortUsage>, crate::SysError> {
    Ok(None)
}
