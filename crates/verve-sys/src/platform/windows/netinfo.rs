//! Windows local network interface collection via `GetAdaptersAddresses`.

use std::net::{Ipv4Addr, Ipv6Addr};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA, ERROR_SUCCESS};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
};

use crate::netinfo::{NetworkInterfaceSummary, is_tun_like_interface, sanitize_label};

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedChunk([u8; 16]);

pub(crate) fn collect() -> Vec<NetworkInterfaceSummary> {
    const {
        assert!(
            std::mem::align_of::<IP_ADAPTER_ADDRESSES_LH>() <= std::mem::align_of::<AlignedChunk>()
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
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let status = Command::new("ipconfig")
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
