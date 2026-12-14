//! Windows local network interface collection via `GetAdaptersAddresses`.

use std::net::{Ipv4Addr, Ipv6Addr};

use windows_sys::Win32::Foundation::{
    ERROR_BUFFER_OVERFLOW, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_DATA, ERROR_NOT_SUPPORTED,
    ERROR_SUCCESS,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, GetExtendedTcpTable, IF_TYPE_PROP_VIRTUAL,
    IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH, MIB_TCP_STATE_CLOSE_WAIT,
    MIB_TCP_STATE_CLOSING, MIB_TCP_STATE_DELETE_TCB, MIB_TCP_STATE_FIN_WAIT1,
    MIB_TCP_STATE_FIN_WAIT2, MIB_TCP_STATE_LAST_ACK, MIB_TCP_STATE_LISTEN, MIB_TCP_STATE_TIME_WAIT,
    MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    TCP_TABLE_OWNER_PID_ALL,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
};

use crate::netinfo::{
    NetworkInterfaceSummary, PhysicalOutboundAddrs, PhysicalOutboundCandidate, TcpPortUsage,
    ipv4_overlaps_bind_target, ipv6_overlaps_ipv4_bind_target, is_tun_like_interface,
    is_usable_physical_ipv4, is_usable_physical_ipv6, sanitize_label,
    select_physical_outbound_addrs,
};

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedChunk([u8; 16]);

fn query_adapters_addresses<T>(
    flags: u32,
    parse: impl FnOnce(*const IP_ADAPTER_ADDRESSES_LH) -> T,
) -> Option<T> {
    const {
        assert!(
            std::mem::align_of::<IP_ADAPTER_ADDRESSES_LH>() <= std::mem::align_of::<AlignedChunk>()
        );
    }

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
                return Some(parse(storage.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()));
            }
            ERROR_BUFFER_OVERFLOW => continue,
            ERROR_NO_DATA => return None,
            other => {
                tracing::warn!(
                    error_code = other,
                    "GetAdaptersAddresses failed while collecting network interfaces"
                );
                return None;
            }
        }
    }

    tracing::warn!("GetAdaptersAddresses exceeded retry limit after buffer size changes");
    None
}

pub(crate) fn collect() -> Vec<NetworkInterfaceSummary> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    query_adapters_addresses(flags, parse_adapter_list).unwrap_or_default()
}

pub(crate) fn discover_physical_outbound_addrs() -> PhysicalOutboundAddrs {
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_INCLUDE_GATEWAYS;
    query_adapters_addresses(flags, parse_physical_outbound_candidates)
        .map(select_physical_outbound_addrs)
        .unwrap_or_default()
}

fn parse_physical_outbound_candidates(
    head: *const IP_ADAPTER_ADDRESSES_LH,
) -> Vec<PhysicalOutboundCandidate> {
    let mut candidates = Vec::new();
    let mut current = head;

    while !current.is_null() {
        // SAFETY: `current` points to a valid IP_ADAPTER_ADDRESSES_LH node owned by `storage`.
        let adapter = unsafe { &*current };

        let is_up = adapter.OperStatus == IfOperStatusUp;
        let is_loopback = adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK;
        let name = sanitize_label(&wide_ptr_to_string(adapter.FriendlyName));
        let description = sanitize_label(&wide_ptr_to_string(adapter.Description));
        let is_tunnel_type =
            adapter.IfType == IF_TYPE_TUNNEL || adapter.IfType == IF_TYPE_PROP_VIRTUAL;
        let is_tun_like =
            !is_loopback && is_tun_like_interface(is_tunnel_type, &name, &description);

        if is_up && !is_loopback && !is_tun_like {
            let mut has_v4_gw = false;
            let mut has_v6_gw = false;
            let mut gw = adapter.FirstGatewayAddress;
            while !gw.is_null() {
                // SAFETY: `gw` is a valid IP_ADAPTER_GATEWAY_ADDRESS_LH node within `storage`.
                let addr = unsafe { &(*gw).Address };
                if !addr.lpSockaddr.is_null() && addr.iSockaddrLength > 0 {
                    let sockaddr_len = addr.iSockaddrLength as usize;
                    // SAFETY: `lpSockaddr` is non-null with at least `iSockaddrLength` bytes.
                    let family = unsafe { (*addr.lpSockaddr).sa_family };
                    if family == AF_INET && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN>() {
                        // SAFETY: Family is AF_INET and buffer covers SOCKADDR_IN.
                        let sin = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN>()) };
                        // SAFETY: Reading the 4-byte network-order representation of IN_ADDR.
                        let octets = unsafe {
                            let b = sin.sin_addr.S_un.S_un_b;
                            [b.s_b1, b.s_b2, b.s_b3, b.s_b4]
                        };
                        if !Ipv4Addr::from(octets).is_unspecified() {
                            has_v4_gw = true;
                        }
                    } else if family == AF_INET6
                        && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN6>()
                    {
                        // SAFETY: Family is AF_INET6 and buffer covers SOCKADDR_IN6.
                        let sin6 = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN6>()) };
                        // SAFETY: Reading the 16-byte network-order representation of IN6_ADDR.
                        let bytes = unsafe { sin6.sin6_addr.u.Byte };
                        if !Ipv6Addr::from(bytes).is_unspecified() {
                            has_v6_gw = true;
                        }
                    }
                }
                // SAFETY: Advances to the next gateway node in the linked list.
                gw = unsafe { (*gw).Next };
            }

            if has_v4_gw || has_v6_gw {
                let mut ipv4 = None;
                let mut ipv6 = None;
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    // SAFETY: `unicast` is a valid IP_ADAPTER_UNICAST_ADDRESS_LH node within `storage`.
                    let addr = unsafe { &(*unicast).Address };
                    if !addr.lpSockaddr.is_null() && addr.iSockaddrLength > 0 {
                        let sockaddr_len = addr.iSockaddrLength as usize;
                        // SAFETY: `lpSockaddr` is non-null with at least `iSockaddrLength` bytes.
                        let family = unsafe { (*addr.lpSockaddr).sa_family };
                        if has_v4_gw
                            && ipv4.is_none()
                            && family == AF_INET
                            && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN>()
                        {
                            // SAFETY: Family is AF_INET and buffer covers SOCKADDR_IN.
                            let sin = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN>()) };
                            // SAFETY: Reading the 4-byte network-order representation of IN_ADDR.
                            let octets = unsafe {
                                let b = sin.sin_addr.S_un.S_un_b;
                                [b.s_b1, b.s_b2, b.s_b3, b.s_b4]
                            };
                            let candidate_ip = Ipv4Addr::from(octets);
                            if is_usable_physical_ipv4(candidate_ip) {
                                ipv4 = Some(candidate_ip);
                            }
                        } else if has_v6_gw
                            && ipv6.is_none()
                            && family == AF_INET6
                            && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN6>()
                        {
                            // SAFETY: Family is AF_INET6 and buffer covers SOCKADDR_IN6.
                            let sin6 = unsafe { &*(addr.lpSockaddr.cast::<SOCKADDR_IN6>()) };
                            // SAFETY: Reading the 16-byte network-order representation of IN6_ADDR.
                            let bytes = unsafe { sin6.sin6_addr.u.Byte };
                            let candidate_ip = Ipv6Addr::from(bytes);
                            if is_usable_physical_ipv6(candidate_ip) {
                                ipv6 = Some(candidate_ip);
                            }
                        }
                    }
                    // SAFETY: Advances to the next unicast address node in the linked list.
                    unicast = unsafe { (*unicast).Next };
                }

                if ipv4.is_some() || ipv6.is_some() {
                    candidates.push(PhysicalOutboundCandidate {
                        ipv4_metric: adapter.Ipv4Metric,
                        ipv4,
                        ipv6_metric: adapter.Ipv6Metric,
                        ipv6,
                    });
                }
            }
        }

        current = adapter.Next;
    }

    candidates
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
                } else if family == AF_INET6 && sockaddr_len >= std::mem::size_of::<SOCKADDR_IN6>()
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

/// Flushes the Windows DNS client resolver cache via `dnsapi.dll!DnsFlushResolverCache`,
/// falling back to hidden `ipconfig /flushdns` (`CREATE_NO_WINDOW`).
pub(crate) fn flush_dns_cache() -> Result<(), crate::SysError> {
    if flush_dns_via_dnsapi() {
        return Ok(());
    }

    tracing::debug!(
        "DnsFlushResolverCache unavailable or returned false; falling back to ipconfig /flushdns"
    );

    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let ipconfig_path = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("ipconfig.exe");

    let status = Command::new(ipconfig_path)
        .arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;

    if status.success() {
        Ok(())
    } else {
        Err(crate::SysError::Io(std::io::Error::other(format!(
            "ipconfig /flushdns exited with status {status}"
        ))))
    }
}

fn flush_dns_via_dnsapi() -> bool {
    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    struct LibraryGuard(HMODULE);
    impl Drop for LibraryGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `LoadLibraryExW`.
                unsafe { FreeLibrary(self.0) };
            }
        }
    }

    let dll_name: Vec<u16> = "dnsapi.dll\0".encode_utf16().collect();
    // SAFETY: `dll_name` is a valid NUL-terminated UTF-16 string.
    let module = unsafe {
        LoadLibraryExW(
            dll_name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return false;
    }
    let _guard = LibraryGuard(module);

    // SAFETY: `module` is a valid loaded HMODULE and the symbol name is NUL-terminated ASCII.
    let proc = unsafe { GetProcAddress(module, c"DnsFlushResolverCache".as_ptr().cast::<u8>()) };
    let Some(proc_fn) = proc else {
        return false;
    };

    type DnsFlushResolverCacheFn = unsafe extern "system" fn() -> i32;
    // SAFETY: `dnsapi.dll!DnsFlushResolverCache` has signature `BOOL WINAPI DnsFlushResolverCache(void)`.
    let flush_fn: DnsFlushResolverCacheFn = unsafe { std::mem::transmute(proc_fn) };
    unsafe { flush_fn() != 0 }
}

/// Inspects live IPv4 and IPv6 Windows TCP tables via `GetExtendedTcpTable`.
pub(crate) fn inspect_tcp_port_usage(
    port: u16,
    allow_lan: bool,
) -> Result<Option<TcpPortUsage>, crate::SysError> {
    let mut usage = TcpPortUsage::default();
    inspect_ipv4_tcp_table(port, allow_lan, &mut usage)?;
    inspect_ipv6_tcp_table(port, allow_lan, &mut usage)?;
    Ok(Some(usage))
}

fn decode_mib_port(raw_port: u32) -> u16 {
    u16::from_be((raw_port & 0xFFFF) as u16)
}

fn classify_tcp_state(state: u32, usage: &mut TcpPortUsage) {
    const LISTEN: u32 = MIB_TCP_STATE_LISTEN as u32;
    const FIN_WAIT1: u32 = MIB_TCP_STATE_FIN_WAIT1 as u32;
    const FIN_WAIT2: u32 = MIB_TCP_STATE_FIN_WAIT2 as u32;
    const CLOSE_WAIT: u32 = MIB_TCP_STATE_CLOSE_WAIT as u32;
    const CLOSING: u32 = MIB_TCP_STATE_CLOSING as u32;
    const LAST_ACK: u32 = MIB_TCP_STATE_LAST_ACK as u32;
    const TIME_WAIT: u32 = MIB_TCP_STATE_TIME_WAIT as u32;
    const DELETE_TCB: u32 = MIB_TCP_STATE_DELETE_TCB as u32;

    match state {
        LISTEN => usage.has_listener = true,
        FIN_WAIT1 | FIN_WAIT2 | CLOSE_WAIT | CLOSING | LAST_ACK | TIME_WAIT | DELETE_TCB => {
            usage.residual_closing_count += 1;
        }
        _ => {}
    }
}

fn query_extended_tcp_table(
    family: u16,
    allow_not_supported: bool,
) -> Result<Option<(Vec<AlignedChunk>, usize)>, crate::SysError> {
    let mut size: u32 = 0;
    // SAFETY: Querying required byte length with a null output pointer is documented by Win32.
    let initial_status = unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            u32::from(family),
            TCP_TABLE_OWNER_PID_ALL,
            0,
        )
    };
    match initial_status {
        ERROR_INSUFFICIENT_BUFFER => {}
        ERROR_NO_DATA => return Ok(None),
        ERROR_NOT_SUPPORTED if allow_not_supported => return Ok(None),
        ERROR_SUCCESS if size == 0 => return Ok(None),
        other => {
            return Err(crate::SysError::Io(std::io::Error::from_raw_os_error(
                other as i32,
            )));
        }
    }

    let mut storage: Vec<AlignedChunk> = Vec::new();
    for _attempt in 0..4 {
        let byte_len = (size as usize).max(std::mem::size_of::<AlignedChunk>());
        let chunks = byte_len.div_ceil(std::mem::size_of::<AlignedChunk>());
        storage.resize(chunks, AlignedChunk([0u8; 16]));
        size = (storage.len() * std::mem::size_of::<AlignedChunk>()) as u32;

        // SAFETY: `storage` is 16-byte aligned and `size` matches its allocated byte length.
        let status = unsafe {
            GetExtendedTcpTable(
                storage.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        match status {
            ERROR_SUCCESS => {
                let valid_bytes =
                    (size as usize).min(storage.len() * std::mem::size_of::<AlignedChunk>());
                return Ok(Some((storage, valid_bytes)));
            }
            ERROR_INSUFFICIENT_BUFFER => continue,
            ERROR_NO_DATA => return Ok(None),
            ERROR_NOT_SUPPORTED if allow_not_supported => return Ok(None),
            other => {
                return Err(crate::SysError::Io(std::io::Error::from_raw_os_error(
                    other as i32,
                )));
            }
        }
    }

    Err(crate::SysError::Io(std::io::Error::other(
        "GetExtendedTcpTable exceeded retry limit after buffer size changes",
    )))
}

fn inspect_ipv4_tcp_table(
    port: u16,
    allow_lan: bool,
    usage: &mut TcpPortUsage,
) -> Result<(), crate::SysError> {
    const {
        assert!(
            std::mem::align_of::<MIB_TCPTABLE_OWNER_PID>() <= std::mem::align_of::<AlignedChunk>()
        );
    }

    let Some((storage, valid_bytes)) = query_extended_tcp_table(AF_INET, false)? else {
        return Ok(());
    };
    let rows_offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
    if valid_bytes < rows_offset {
        return Ok(());
    }

    let table_ptr = storage.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
    // SAFETY: `storage` is 16-byte aligned and at least `rows_offset` bytes long, covering `dwNumEntries`.
    let num_entries = unsafe { (*table_ptr).dwNumEntries as usize };
    let max_rows = (valid_bytes - rows_offset) / std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
    let count = num_entries.min(max_rows);
    if count == 0 {
        return Ok(());
    }

    // SAFETY: `rows_offset + count * size_of::<MIB_TCPROW_OWNER_PID>() <= valid_bytes` and properly aligned.
    let rows = unsafe {
        let rows_ptr = storage
            .as_ptr()
            .cast::<u8>()
            .add(rows_offset)
            .cast::<MIB_TCPROW_OWNER_PID>();
        std::slice::from_raw_parts(rows_ptr, count)
    };

    for row in rows {
        if decode_mib_port(row.dwLocalPort) != port {
            continue;
        }
        let local_addr = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes());
        if ipv4_overlaps_bind_target(local_addr, allow_lan) {
            classify_tcp_state(row.dwState, usage);
        }
    }

    Ok(())
}

fn inspect_ipv6_tcp_table(
    port: u16,
    allow_lan: bool,
    usage: &mut TcpPortUsage,
) -> Result<(), crate::SysError> {
    const {
        assert!(
            std::mem::align_of::<MIB_TCP6TABLE_OWNER_PID>() <= std::mem::align_of::<AlignedChunk>()
        );
    }

    let Some((storage, valid_bytes)) = query_extended_tcp_table(AF_INET6, true)? else {
        return Ok(());
    };
    let rows_offset = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
    if valid_bytes < rows_offset {
        return Ok(());
    }

    let table_ptr = storage.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
    // SAFETY: `storage` is 16-byte aligned and at least `rows_offset` bytes long, covering `dwNumEntries`.
    let num_entries = unsafe { (*table_ptr).dwNumEntries as usize };
    let max_rows = (valid_bytes - rows_offset) / std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
    let count = num_entries.min(max_rows);
    if count == 0 {
        return Ok(());
    }

    // SAFETY: `rows_offset + count * size_of::<MIB_TCP6ROW_OWNER_PID>() <= valid_bytes` and properly aligned.
    let rows = unsafe {
        let rows_ptr = storage
            .as_ptr()
            .cast::<u8>()
            .add(rows_offset)
            .cast::<MIB_TCP6ROW_OWNER_PID>();
        std::slice::from_raw_parts(rows_ptr, count)
    };

    for row in rows {
        if decode_mib_port(row.dwLocalPort) != port {
            continue;
        }
        let local_addr = Ipv6Addr::from(row.ucLocalAddr);
        if ipv6_overlaps_ipv4_bind_target(local_addr, allow_lan) {
            classify_tcp_state(row.dwState, usage);
        }
    }

    Ok(())
}
