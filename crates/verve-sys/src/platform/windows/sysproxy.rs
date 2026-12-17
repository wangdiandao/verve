//! Native Windows WinINET system proxy implementation with per-connection LAN + RAS/VPN
//! snapshot/restoration, `ProxySettingsPerUser` policy enforcement, `DefaultConnectionSettings`
//! binary fallback parsing, PAC (`AutoConfigURL`) / `AutoDetect` preservation, and loss-free
//! proxy server parsing.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, ERROR_SUCCESS, GlobalFree, HGLOBAL};
use windows_sys::Win32::NetworkManagement::Rras::{RASCONNW, RasEnumConnectionsW};
use windows_sys::Win32::Networking::WinInet::{
    INTERNET_OPTION_PER_CONNECTION_OPTION, INTERNET_OPTION_PROXY_SETTINGS_CHANGED,
    INTERNET_OPTION_REFRESH, INTERNET_PER_CONN_AUTOCONFIG_URL, INTERNET_PER_CONN_FLAGS,
    INTERNET_PER_CONN_OPTION_LISTW, INTERNET_PER_CONN_OPTIONW, INTERNET_PER_CONN_OPTIONW_0,
    INTERNET_PER_CONN_PROXY_BYPASS, INTERNET_PER_CONN_PROXY_SERVER, InternetQueryOptionW,
    InternetSetOptionW, PROXY_TYPE_AUTO_DETECT, PROXY_TYPE_AUTO_PROXY_URL, PROXY_TYPE_DIRECT,
    PROXY_TYPE_PROXY,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_BINARY, REG_DWORD, REG_EXPAND_SZ,
    REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};

use crate::SysError;
use crate::sysproxy::{
    SystemProxyConnectionState, SystemProxyState, WINDOWS_MAX_BYPASS_CHARS, format_proxy_server,
    parse_proxy_server, sanitize_windows_bypass_list,
};

const INTERNET_SETTINGS_SUBKEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Internet Settings";
const INTERNET_CONNECTIONS_SUBKEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Internet Settings\Connections";
const PROXY_POLICY_SUBKEY: &str =
    r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings";
const ERROR_RAS_BUFFER_TOO_SMALL: u32 = 603;

fn wide_null(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// SAFETY: `ptr` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `ptr` is NUL-terminated UTF-16.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `ptr` is valid for `len` `u16` code units.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf16_lossy(slice)
}

struct GlobalAllocGuard(*mut u16);

impl Drop for GlobalAllocGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: WinINET allocates returned `pszValue` strings via `GlobalAlloc`.
            unsafe {
                GlobalFree(self.0 as HGLOBAL);
            }
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an opened HKEY returned by `RegOpenKeyExW`.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

/// Checks Windows enterprise policy `ProxySettingsPerUser` under HKLM.
///
/// Returns `true` when proxy settings are stored per-user (`HKCU`, the Windows default),
/// or `false` when Group Policy enforces machine-wide proxy settings (`HKLM`, value `0`).
pub(crate) fn is_proxy_settings_per_user() -> bool {
    let subkey = wide_null(PROXY_POLICY_SUBKEY);
    let value_name = wide_null("ProxySettingsPerUser");
    let mut hkey: HKEY = ptr::null_mut();

    // SAFETY: Opening a read-only HKLM policy key with NUL-terminated UTF-16 path.
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return true;
    }
    let _guard = RegKeyGuard(hkey);

    let mut reg_type: u32 = 0;
    let mut dword_val: u32 = 1;
    let mut cb_data: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `dword_val` is valid for `cb_data` bytes.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            (&raw mut dword_val).cast(),
            &mut cb_data,
        )
    };
    if query_status == ERROR_SUCCESS && reg_type == REG_DWORD {
        dword_val != 0
    } else {
        true
    }
}

fn read_registry_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let wide = wide_null(name);
    let mut reg_type: u32 = 0;
    let mut val: u32 = 0;
    let mut cb_data: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `val` is valid for `cb_data` bytes.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            (&raw mut val).cast(),
            &mut cb_data,
        )
    };
    (status == ERROR_SUCCESS && reg_type == REG_DWORD).then_some(val)
}

fn read_registry_string(hkey: HKEY, name: &str) -> Option<String> {
    let wide = wide_null(name);
    let mut reg_type: u32 = 0;
    let mut cb_data: u32 = 0;
    // SAFETY: Size query with null output buffer.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut cb_data,
        )
    };
    let is_string_type = reg_type == REG_SZ || reg_type == REG_EXPAND_SZ;
    if status != ERROR_SUCCESS || !is_string_type || cb_data == 0 {
        return None;
    }

    let u16_len = (cb_data as usize).div_ceil(std::mem::size_of::<u16>());
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: `buf` has `actual_bytes` capacity.
    let read_status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr().cast(),
            &mut actual_bytes,
        )
    };
    if read_status != ERROR_SUCCESS || !(reg_type == REG_SZ || reg_type == REG_EXPAND_SZ) {
        return None;
    }

    let char_count = (actual_bytes as usize) / std::mem::size_of::<u16>();
    let trimmed_end = buf[..char_count.min(buf.len())]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(char_count.min(buf.len()));
    Some(String::from_utf16_lossy(&buf[..trimmed_end]))
}

fn read_registry_binary(hkey: HKEY, name: &str) -> Option<Vec<u8>> {
    let wide = wide_null(name);
    let mut reg_type: u32 = 0;
    let mut cb_data: u32 = 0;
    // SAFETY: Size query with null output buffer.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            ptr::null_mut(),
            &mut cb_data,
        )
    };
    if status != ERROR_SUCCESS || reg_type != REG_BINARY || cb_data == 0 {
        return None;
    }

    let mut buf = vec![0u8; cb_data as usize];
    let mut actual_bytes = cb_data;
    // SAFETY: `buf` has `actual_bytes` capacity.
    let read_status = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            ptr::null_mut(),
            &mut reg_type,
            buf.as_mut_ptr(),
            &mut actual_bytes,
        )
    };
    if read_status != ERROR_SUCCESS || reg_type != REG_BINARY {
        return None;
    }
    buf.truncate(actual_bytes as usize);
    Some(buf)
}

/// Parses the WinINET `PROXY_TYPE_*` flags word from a `DefaultConnectionSettings` binary blob.
///
/// Layout:
/// - `[0..4]`: little-endian format version (`0x3C` or `0x46`)
/// - `[4..8]`: little-endian revision counter
/// - `[8..12]`: little-endian `PROXY_TYPE_*` bitmask (`0x01` Direct, `0x02` Proxy,
///   `0x04` AutoProxyUrl, `0x08` AutoDetect)
fn parse_default_connection_settings_flags(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 12 {
        return None;
    }
    let version = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if !(0x3C..=0x46).contains(&version) {
        return None;
    }
    let flags = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    Some(flags)
}

fn read_default_connection_settings_flags(root: HKEY) -> Option<u32> {
    let subkey = wide_null(INTERNET_CONNECTIONS_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: Opening read-only Internet Settings\Connections registry key.
    let status = unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }
    let _guard = RegKeyGuard(hkey);
    let raw = read_registry_binary(hkey, "DefaultConnectionSettings")?;
    parse_default_connection_settings_flags(&raw)
}

fn query_registry_fallback() -> Result<SystemProxyState, SysError> {
    let root = if is_proxy_settings_per_user() {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    };
    let subkey = wide_null(INTERNET_SETTINGS_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();

    // SAFETY: Opening read-only Internet Settings registry key.
    let status = unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS || hkey.is_null() {
        // Fresh Windows profiles may not have created Internet Settings values yet.
        return Ok(SystemProxyState::default());
    }
    let _guard = RegKeyGuard(hkey);

    let dcs_flags = read_default_connection_settings_flags(root);
    let enable = match dcs_flags {
        Some(flags) => (flags & PROXY_TYPE_PROXY) != 0,
        None => read_registry_dword(hkey, "ProxyEnable").unwrap_or(0) == 1,
    };
    let raw_server_str = read_registry_string(hkey, "ProxyServer").unwrap_or_default();
    let parsed = parse_proxy_server(&raw_server_str);
    let bypass = read_registry_string(hkey, "ProxyOverride").unwrap_or_default();
    let raw_pac = read_registry_string(hkey, "AutoConfigURL")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let auto_config_url = match dcs_flags {
        Some(flags) => {
            if (flags & PROXY_TYPE_AUTO_PROXY_URL) != 0 {
                raw_pac
            } else {
                None
            }
        }
        None => raw_pac,
    };
    let auto_detect = match dcs_flags {
        Some(flags) => (flags & PROXY_TYPE_AUTO_DETECT) != 0,
        None => read_registry_dword(hkey, "AutoDetect").unwrap_or(0) != 0,
    };

    Ok(SystemProxyState {
        enable,
        host: parsed.host,
        port: parsed.port,
        bypass,
        raw_server: parsed.raw_server,
        auto_config_url,
        auto_detect,
        connections: BTreeMap::new(),
    })
}

/// Queries the current Windows WinINET LAN system proxy state plus every enumerated RAS/VPN
/// dial-up connection's independent proxy/PAC state.
///
/// Never fails on fresh Windows installations, missing registry values, empty `ProxyServer`,
/// hostnames, scheme prefixes, or per-protocol `http=...;https=...` proxy strings.
pub(crate) fn get_current_detailed() -> Result<SystemProxyState, SysError> {
    let mut state = match query_wininet_connection(None) {
        Ok(state) => state,
        Err(err) => {
            tracing::debug!(
                error = %err,
                "InternetQueryOptionW failed; falling back to Windows Internet Settings registry"
            );
            query_registry_fallback()?
        }
    };

    for conn in enumerate_ras_connections() {
        let name = String::from_utf16_lossy(&conn[..conn.len().saturating_sub(1)]);
        if name.is_empty() {
            continue;
        }
        match query_wininet_connection(Some(&conn)) {
            Ok(conn_state) => {
                state
                    .connections
                    .insert(name, SystemProxyConnectionState::from_state(&conn_state));
            }
            Err(err) => {
                tracing::debug!(
                    ras_connection = %name,
                    error = %err,
                    "failed to query WinINET proxy state for RAS/VPN connection"
                );
            }
        }
    }

    Ok(state)
}

fn query_wininet_connection(connection_wide: Option<&[u16]>) -> Result<SystemProxyState, SysError> {
    let mut options = [
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_FLAGS,
            Value: INTERNET_PER_CONN_OPTIONW_0 { dwValue: 0 },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_SERVER,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: ptr::null_mut(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_BYPASS,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: ptr::null_mut(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_AUTOCONFIG_URL,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: ptr::null_mut(),
            },
        },
    ];

    let mut list = INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: u32::try_from(std::mem::size_of::<INTERNET_PER_CONN_OPTION_LISTW>())
            .expect("INTERNET_PER_CONN_OPTION_LISTW size fits in u32"),
        pszConnection: connection_wide.map_or(ptr::null_mut(), |buf| buf.as_ptr().cast_mut()),
        dwOptionCount: u32::try_from(options.len()).expect("option count fits in u32"),
        dwOptionError: 0,
        pOptions: options.as_mut_ptr(),
    };
    let mut list_size = list.dwSize;

    // SAFETY: `list` and `options` are properly initialized and alive for this call.
    let ok = unsafe {
        InternetQueryOptionW(
            ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&raw mut list).cast(),
            &raw mut list_size,
        )
    };
    if ok == 0 {
        return Err(SysError::Proxy(format!(
            "InternetQueryOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION) failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    // SAFETY: Option indices match the requested option types and WinINET allocates string outputs
    // with `GlobalAlloc`; RAII guards guarantee `GlobalFree` runs on all paths.
    let flags = unsafe { options[0].Value.dwValue };
    let server_ptr = unsafe { options[1].Value.pszValue };
    let bypass_ptr = unsafe { options[2].Value.pszValue };
    let pac_ptr = unsafe { options[3].Value.pszValue };
    let _server_guard = GlobalAllocGuard(server_ptr);
    let _bypass_guard = GlobalAllocGuard(bypass_ptr);
    let _pac_guard = GlobalAllocGuard(pac_ptr);

    let raw_server_str = unsafe { wide_ptr_to_string(server_ptr) };
    let bypass = unsafe { wide_ptr_to_string(bypass_ptr) };
    let raw_pac = unsafe { wide_ptr_to_string(pac_ptr) };

    let parsed = parse_proxy_server(&raw_server_str);
    let enable = (flags & PROXY_TYPE_PROXY) != 0;
    let auto_detect = (flags & PROXY_TYPE_AUTO_DETECT) != 0;
    let auto_config_url = if (flags & PROXY_TYPE_AUTO_PROXY_URL) != 0 {
        let trimmed = raw_pac.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    } else {
        None
    };

    Ok(SystemProxyState {
        enable,
        host: parsed.host,
        port: parsed.port,
        bypass,
        raw_server: parsed.raw_server,
        auto_config_url,
        auto_detect,
        connections: BTreeMap::new(),
    })
}

fn zeroed_ras_conn(conn_size: u32) -> RASCONNW {
    // SAFETY: `RASCONNW` is a plain C POD struct of handles, integers, and fixed-size integer arrays.
    let mut conn: RASCONNW = unsafe { std::mem::zeroed() };
    conn.dwSize = conn_size;
    conn
}

/// Enumerates only currently active/connected Windows RAS/VPN dial-up connection names via
/// `RasEnumConnectionsW` so disconnected phonebook entries never trigger spurious System Proxy
/// Guard drift or unnecessary WinINET broadcasts.
fn enumerate_ras_connections() -> Vec<Vec<u16>> {
    let conn_size =
        u32::try_from(std::mem::size_of::<RASCONNW>()).expect("RASCONNW size fits in u32");
    let mut conns = vec![zeroed_ras_conn(conn_size)];
    let mut cb = conn_size;
    let mut count: u32 = 0;

    // SAFETY: `conns` has 1 initialized `RASCONNW` with `dwSize` set as required by Win32.
    let mut status =
        unsafe { RasEnumConnectionsW(conns.as_mut_ptr(), &raw mut cb, &raw mut count) };

    if status == ERROR_RAS_BUFFER_TOO_SMALL && cb > 0 {
        let needed = (cb as usize)
            .div_ceil(std::mem::size_of::<RASCONNW>())
            .max(count as usize)
            .max(1);
        conns = vec![zeroed_ras_conn(conn_size); needed];
        cb = u32::try_from(conns.len() * std::mem::size_of::<RASCONNW>()).unwrap_or(u32::MAX);
        // SAFETY: `conns` is sized to hold `cb` bytes and each element has `dwSize` set.
        status = unsafe { RasEnumConnectionsW(conns.as_mut_ptr(), &raw mut cb, &raw mut count) };
    }

    if status != ERROR_SUCCESS {
        tracing::debug!(
            error_code = status,
            "RasEnumConnectionsW did not return active dial-up connections; continuing with LAN connection only"
        );
        return Vec::new();
    }

    let valid_count = (count as usize).min(conns.len());
    let mut seen = BTreeSet::new();
    let mut names = Vec::with_capacity(valid_count);
    for conn in &conns[..valid_count] {
        let nul_pos = conn
            .szEntryName
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(conn.szEntryName.len());
        if nul_pos > 0 {
            let label = String::from_utf16_lossy(&conn.szEntryName[..nul_pos]);
            if seen.insert(label) {
                let mut wide = Vec::with_capacity(nul_pos + 1);
                wide.extend_from_slice(&conn.szEntryName[..nul_pos]);
                wide.push(0);
                names.push(wide);
            }
        }
    }
    names
}

struct WinInetSetError {
    io: std::io::Error,
    /// `dwOptionError` returned by WinINET (1-based option index when set; 0 if unspecified).
    option_error: u32,
}

fn set_wininet_options(
    connection_wide: Option<&[u16]>,
    flags: u32,
    server: &str,
    bypass: &str,
    pac_url: &str,
) -> Result<(), WinInetSetError> {
    let mut server_w = wide_null(server);
    let mut bypass_w = wide_null(bypass);
    let mut pac_w = wide_null(pac_url);

    let mut options = [
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_FLAGS,
            Value: INTERNET_PER_CONN_OPTIONW_0 { dwValue: flags },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_SERVER,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: server_w.as_mut_ptr(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_PROXY_BYPASS,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: bypass_w.as_mut_ptr(),
            },
        },
        INTERNET_PER_CONN_OPTIONW {
            dwOption: INTERNET_PER_CONN_AUTOCONFIG_URL,
            Value: INTERNET_PER_CONN_OPTIONW_0 {
                pszValue: pac_w.as_mut_ptr(),
            },
        },
    ];

    let mut list = INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: u32::try_from(std::mem::size_of::<INTERNET_PER_CONN_OPTION_LISTW>())
            .expect("INTERNET_PER_CONN_OPTION_LISTW size fits in u32"),
        pszConnection: connection_wide.map_or(ptr::null_mut(), |buf| buf.as_ptr().cast_mut()),
        dwOptionCount: u32::try_from(options.len()).expect("option count fits in u32"),
        dwOptionError: 0,
        pOptions: options.as_mut_ptr(),
    };

    // SAFETY: `list`, `options`, and all wide string buffers stay alive for the full call.
    let ok = unsafe {
        InternetSetOptionW(
            ptr::null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&raw mut list).cast(),
            list.dwSize,
        )
    };
    if ok == 0 {
        return Err(WinInetSetError {
            io: std::io::Error::last_os_error(),
            option_error: list.dwOptionError,
        });
    }
    Ok(())
}

fn is_invalid_parameter(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
}

/// Maps WinINET `dwOptionError` (1-based index into our 4-element `[flags, server, bypass, pac]`
/// option array) to a human-readable field name when identifiable.
fn option_error_field(option_error: u32) -> Option<&'static str> {
    match option_error {
        1 => Some("flags"),
        2 => Some("server"),
        3 => Some("bypass"),
        4 => Some("pac_url"),
        _ => None,
    }
}

/// Writes one connection's options, trying each bypass candidate in order while WinINET rejects
/// the request with `ERROR_INVALID_PARAMETER` (os error 87) attributable to the bypass list.
///
/// A rejected `InternetSetOptionW` call leaves the connection untouched, so retries never stack
/// partial state on top of each other.
fn set_connection_options(
    connection_wide: Option<&[u16]>,
    flags: u32,
    server: &str,
    bypass_candidates: &[String],
    pac_url: &str,
) -> Result<(), SysError> {
    let mut rejected: Option<&str> = None;
    let mut last_option_error: u32 = 0;

    for bypass in bypass_candidates {
        if let Some(rejected) = rejected {
            if bypass.is_empty() {
                tracing::error!(
                    rejected_bypass = %rejected,
                    "WinINET rejected the original proxy bypass list; restoring with an empty bypass list, the original entries are lost"
                );
            } else {
                tracing::warn!(
                    rejected_bypass = %rejected,
                    bypass = %bypass,
                    "WinINET rejected the proxy bypass list; retrying without entries it cannot express"
                );
            }
        }
        match set_wininet_options(connection_wide, flags, server, bypass, pac_url) {
            Ok(()) => return Ok(()),
            Err(err) if is_invalid_parameter(&err.io) => {
                last_option_error = err.option_error;
                if matches!(
                    option_error_field(err.option_error),
                    Some("server" | "pac_url")
                ) {
                    let field = option_error_field(err.option_error).unwrap_or("unknown");
                    return Err(SysError::Proxy(format!(
                        "WinINET rejected the proxy {field} setting (os error 87, option_error={}): server `{server}`, pac_url `{pac_url}`",
                        err.option_error
                    )));
                }
                rejected = Some(bypass);
            }
            Err(err) => {
                return Err(SysError::Proxy(format!(
                    "InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION) failed: {}",
                    err.io
                )));
            }
        }
    }

    let detail = match option_error_field(last_option_error) {
        Some("server") => format!("WinINET rejected proxy server `{server}` (os error 87)"),
        Some("pac_url") => format!("WinINET rejected PAC URL `{pac_url}` (os error 87)"),
        _ => format!(
            "WinINET rejected the proxy settings (os error 87, option_error={last_option_error}): \
             server `{server}`, pac_url `{pac_url}`, bypass `{}`; remove unsupported entries \
             (CIDR prefixes, bare IPv6, non-numeric ports) or shorten the bypass list to <= {WINDOWS_MAX_BYPASS_CHARS} characters",
            rejected.unwrap_or_default()
        ),
    };
    Err(SysError::Proxy(detail))
}

/// Bypass lists to try, in order, when writing `state`.
///
/// The raw list goes first (when <= [`WINDOWS_MAX_BYPASS_CHARS`]) because a restored pre-takeover
/// list may hold entries WinINET accepts that the sanitizer does not recognise; Verve's own
/// takeover list is already sanitized and bounded, so both collapse into one candidate. The empty
/// list is a last resort only while the manual proxy is disabled, where the bypass list is inert.
fn bypass_candidates(state: &SystemProxyState) -> Vec<String> {
    let raw_trimmed = state.bypass.trim().to_owned();
    let sanitized = sanitize_windows_bypass_list(&state.bypass)
        .entries
        .join(";");
    let mut candidates = Vec::with_capacity(3);
    if raw_trimmed.encode_utf16().count() <= WINDOWS_MAX_BYPASS_CHARS {
        candidates.push(raw_trimmed);
    }
    candidates.push(sanitized);
    if !state.enable {
        candidates.push(String::new());
    }
    candidates.dedup();
    candidates
}

fn broadcast_wininet_refresh() {
    // SAFETY: Null handle + zero buffer notifies all WinINET consumers to reload proxy settings.
    unsafe {
        if InternetSetOptionW(
            ptr::null(),
            INTERNET_OPTION_PROXY_SETTINGS_CHANGED,
            ptr::null(),
            0,
        ) == 0
        {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "InternetSetOptionW(INTERNET_OPTION_PROXY_SETTINGS_CHANGED) failed"
            );
        }
        if InternetSetOptionW(ptr::null(), INTERNET_OPTION_REFRESH, ptr::null(), 0) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "InternetSetOptionW(INTERNET_OPTION_REFRESH) failed"
            );
        }
    }
}

fn apply_single_connection(
    connection_wide: Option<&[u16]>,
    state: &SystemProxyState,
) -> Result<(), SysError> {
    let server = format_proxy_server(state);
    let pac_url = state
        .auto_config_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let bypass_candidates = bypass_candidates(state);

    let mut flags = PROXY_TYPE_DIRECT;
    if state.enable && !server.is_empty() {
        flags |= PROXY_TYPE_PROXY;
    }
    if !pac_url.is_empty() {
        flags |= PROXY_TYPE_AUTO_PROXY_URL;
    }
    if state.auto_detect {
        flags |= PROXY_TYPE_AUTO_DETECT;
    }

    set_connection_options(connection_wide, flags, &server, &bypass_candidates, pac_url)
}

/// Applies `state` to Windows WinINET across LAN (`NULL`) and all RAS/VPN dial-up connections,
/// verifying `ProxySettingsPerUser` policy before writing, restoring each RAS connection's own
/// saved state when present in `state.connections`, never writing `":0"`, falling back to a
/// WinINET-compatible bypass list when the requested one is rejected, and broadcasting
/// `INTERNET_OPTION_PROXY_SETTINGS_CHANGED` + `INTERNET_OPTION_REFRESH`.
pub(crate) fn apply_detailed(state: &SystemProxyState) -> Result<(), SysError> {
    if !is_proxy_settings_per_user() {
        if !crate::elevation::is_process_elevated() {
            return Err(SysError::Proxy(
                "Windows Group Policy enforces machine-wide proxy settings (ProxySettingsPerUser = 0); \
                 administrator privileges or changing the policy are required to modify the system proxy"
                    .into(),
            ));
        }
        tracing::warn!(
            "ProxySettingsPerUser = 0 (machine-wide HKLM proxy policy); applying system proxy settings with administrator privileges"
        );
    }

    apply_single_connection(None, state)?;

    let mut target_connections: BTreeSet<String> = enumerate_ras_connections()
        .into_iter()
        .map(|wide| String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)]))
        .filter(|name| !name.is_empty())
        .collect();
    for saved_name in state.connections.keys() {
        if !saved_name.is_empty() {
            target_connections.insert(saved_name.clone());
        }
    }

    for name in target_connections {
        let conn = wide_null(&name);
        let target_state = state
            .connections
            .get(&name)
            .map(SystemProxyConnectionState::to_state);
        let conn_state = target_state.as_ref().unwrap_or(state);
        if let Err(err) = apply_single_connection(Some(&conn), conn_state) {
            tracing::warn!(
                ras_connection = %name,
                error = %err,
                "failed to apply WinINET proxy settings to RAS/VPN connection"
            );
        }
    }

    broadcast_wininet_refresh();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_candidates_prefer_raw_then_sanitized_and_clear_only_when_disabled() {
        let takeover = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7897,
            bypass: "localhost;[::1];<local>".into(),
            ..Default::default()
        };
        assert_eq!(bypass_candidates(&takeover), ["localhost;[::1];<local>"]);

        let legacy_enabled = SystemProxyState {
            bypass: "localhost;::1;192.168.0.0/16;fe80::/10".into(),
            ..takeover.clone()
        };
        assert_eq!(
            bypass_candidates(&legacy_enabled),
            [
                "localhost;::1;192.168.0.0/16;fe80::/10",
                "localhost;[::1];192.168.*",
            ]
        );

        let legacy_disabled = SystemProxyState {
            enable: false,
            ..legacy_enabled
        };
        assert_eq!(
            bypass_candidates(&legacy_disabled),
            [
                "localhost;::1;192.168.0.0/16;fe80::/10",
                "localhost;[::1];192.168.*",
                "",
            ]
        );

        // Oversized raw bypass (>2000 chars) skips directly to sanitized truncated list.
        let oversized = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7897,
            bypass: (0..200)
                .map(|i| format!("host-{i:03}.corp.internal.example.com"))
                .collect::<Vec<_>>()
                .join(";"),
            ..Default::default()
        };
        let cands = bypass_candidates(&oversized);
        assert_eq!(cands.len(), 1);
        assert!(cands[0].encode_utf16().count() <= WINDOWS_MAX_BYPASS_CHARS);

        assert_eq!(bypass_candidates(&SystemProxyState::default()), [""]);
    }

    #[test]
    fn default_connection_settings_binary_flags_parse_accurately() {
        let mut blob = vec![0u8; 16];
        // Version 0x46 (70), counter 1, flags = DIRECT (1) | PROXY (2) | AUTO_DETECT (8) = 0x0B.
        blob[0..4].copy_from_slice(&0x46u32.to_le_bytes());
        blob[4..8].copy_from_slice(&1u32.to_le_bytes());
        blob[8..12].copy_from_slice(&0x0Bu32.to_le_bytes());
        let flags = parse_default_connection_settings_flags(&blob).unwrap();
        assert_ne!(flags & PROXY_TYPE_PROXY, 0);
        assert_eq!(flags & PROXY_TYPE_AUTO_PROXY_URL, 0);
        assert_ne!(flags & PROXY_TYPE_AUTO_DETECT, 0);

        // Truncated or unrecognized version returns None.
        assert_eq!(parse_default_connection_settings_flags(&[0x46, 0, 0]), None);
        blob[0..4].copy_from_slice(&0x99u32.to_le_bytes());
        assert_eq!(parse_default_connection_settings_flags(&blob), None);
    }

    #[test]
    fn windows_wininet_read_only_query_succeeds() {
        // Read-only query: must never error regardless of whether proxy is enabled, empty,
        // hostname-based, scheme-prefixed, or per-protocol on this machine. Tests must never call
        // `set_wininet_options`: WinINET silently applies unknown connection names to the LAN.
        let state = get_current_detailed().expect("WinINET proxy query must succeed");
        let _ = is_proxy_settings_per_user();
        let _ = enumerate_ras_connections();
        // Formatting a disabled empty state must never produce `":0"`.
        let empty = SystemProxyState::default();
        assert_eq!(format_proxy_server(&empty), "");
        let _ = state.to_snapshot();
    }
}
