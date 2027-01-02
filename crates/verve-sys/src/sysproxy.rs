//! System proxy takeover, OS-aware default bypass presets, atomic snapshot persistence,
//! drift detection, and resilient crash self-healing.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::SysError;

/// File name of the atomic takeover marker stored inside the runtime directory.
const TAKEOVER_MARKER_FILE: &str = "sysproxy_takeover.json";

/// Returns the complete default OS system proxy bypass list for the current platform.
///
/// - **Windows**: WinINET wildcard list (`localhost`, `127.*`, `[::1]`, `10.*`,
///   `172.16.*`–`172.31.*`, `192.168.*`, `169.254.*`, `*.local`, `*.lan`, `*.internal`,
///   `*.home.arpa`, `*.localdomain`, `100.64.*`–`100.127.*`, `<local>`), totaling 853 / 2000
///   UTF-16 code units when `;`-joined.
/// - **macOS**: CIDR + local domain list (`127.0.0.1`, `192.168.0.0/16`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `100.64.0.0/10`, `169.254.0.0/16`, `localhost`, `*.local`, `*.lan`,
///   `*.internal`, `*.home.arpa`, `*.localdomain`, `::1`, `<local>`).
/// - **Linux**: CIDR + local domain list (`localhost`, `127.0.0.1`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`, `169.254.0.0/16`, `::1`, `*.local`,
///   `*.lan`, `*.internal`, `*.home.arpa`, `*.localdomain`).
pub fn default_sysproxy_bypass() -> Vec<String> {
    crate::platform::default_sysproxy_bypass()
}

/// Returns the high-priority core default OS system proxy bypass list for the current platform.
///
/// On Windows this comprises the 249 UTF-16 code unit core set (loopback, RFC1918, `169.254.*`,
/// LAN domain suffixes, and `<local>`) that is always placed ahead of user custom entries.
pub fn default_sysproxy_bypass_core() -> Vec<String> {
    crate::platform::default_sysproxy_bypass_core()
}

/// Returns the extended default OS system proxy bypass list for the current platform.
///
/// On Windows this contains the 64 WinINET wildcard entries for `100.64.0.0/10` (604 UTF-16 code
/// units), allocated after user custom entries so long custom bypass lists are never truncated by
/// defaults. On macOS and Linux this is empty because CIDR `100.64.0.0/10` lives directly in
/// [`default_sysproxy_bypass_core`].
pub fn default_sysproxy_bypass_extended() -> Vec<String> {
    crate::platform::default_sysproxy_bypass_extended()
}

/// Human-readable label recorded in [`ResolvedBypass::dropped`] when Windows extended CGNAT
/// defaults (`100.64.*`–`100.127.*`) yield as a whole to preserve custom bypass entries within
/// [`WINDOWS_MAX_BYPASS_CHARS`].
const WINDOWS_EXTENDED_DEFAULT_LABEL: &str = "100.64.0.0/10";

/// Upper bound on how many WinINET wildcard entries a single IPv4 CIDR may expand into.
///
/// `/10` (64 entries) and `/12` (16 entries) are expanded; broader non-octet-aligned prefixes such
/// as `/9` are dropped instead of flooding the bypass list.
const MAX_CIDR_WILDCARDS: u32 = 64;

/// Maximum UTF-16 code unit length enforced for Windows WinINET `ProxyOverride`.
///
/// WinINET rejects or silently truncates `ProxyOverride` values above ~2064 characters; keeping
/// the joined list at or below 2000 UTF-16 code units avoids `ERROR_INVALID_PARAMETER` (87) and
/// false proxy-guard drift loops.
pub const WINDOWS_MAX_BYPASS_CHARS: usize = 2000;

/// Effective system proxy bypass list together with the tokens that the host OS proxy settings
/// cannot express (or that exceeded platform length limits) and were therefore dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedBypass {
    /// Normalized, case-insensitively deduplicated entries in their original order
    /// (with `<local>` placed last on Windows).
    pub entries: Vec<String>,
    /// Raw tokens rejected by the platform syntax rules (for example IPv6 CIDR on Windows),
    /// overflow entries truncated due to the platform length ceiling, or extended defaults
    /// (`100.64.0.0/10`) omitted to preserve custom entries within the ceiling.
    pub dropped: Vec<String>,
    /// `true` when Windows extended defaults (`100.64.0.0/10`) yielded as a whole to stay within
    /// [`WINDOWS_MAX_BYPASS_CHARS`] while keeping core defaults and user custom entries.
    pub extended_defaults_omitted: bool,
}

impl ResolvedBypass {
    /// Splits every item on `;`, `,`, and whitespace, normalizes each token with `normalize`
    /// (`None` drops the token), and deduplicates case-insensitively in order.
    fn collect<'a>(
        items: impl IntoIterator<Item = &'a str>,
        normalize: fn(&str) -> Option<Vec<String>>,
    ) -> Self {
        let mut seen = HashSet::new();
        Self::collect_with_seen(items, normalize, &mut seen)
    }

    fn collect_with_seen<'a>(
        items: impl IntoIterator<Item = &'a str>,
        normalize: fn(&str) -> Option<Vec<String>>,
        seen: &mut HashSet<String>,
    ) -> Self {
        let mut resolved = Self::default();
        let tokens = items
            .into_iter()
            .flat_map(|item| item.split(|c: char| c == ';' || c == ',' || c.is_whitespace()))
            .filter(|token| !token.is_empty());
        for token in tokens {
            match normalize(token) {
                Some(entries) => {
                    for entry in entries {
                        if seen.insert(entry.to_ascii_lowercase()) {
                            resolved.entries.push(entry);
                        }
                    }
                }
                None => resolved.dropped.push(token.to_owned()),
            }
        }
        resolved
    }

    /// Finalizes a Windows WinINET bypass list:
    /// 1. Moves `<local>` to the very end (after all custom entries), matching WinINET convention.
    /// 2. Enforces [`WINDOWS_MAX_BYPASS_CHARS`] (`<= 2000` UTF-16 code units) deterministically in
    ///    priority order, reserving space for `;<local>` when `<local>` is present and recording
    ///    any overflow entries in [`Self::dropped`].
    fn finalize_windows(self) -> Self {
        self.finalize_windows_with_extended(Vec::new())
    }

    /// Finalizes a Windows WinINET bypass list using the two-tier budget:
    /// `core defaults + user custom entries -> extended defaults (yielding as a whole when space
    /// is insufficient) -> reserved <local> at the very end`.
    fn finalize_windows_with_extended(mut self, extended: Vec<String>) -> Self {
        let mut has_local = false;
        let mut non_local = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if entry.eq_ignore_ascii_case("<local>") {
                has_local = true;
            } else {
                non_local.push(entry);
            }
        }

        const LOCAL_TOKEN: &str = "<local>";
        let local_len = LOCAL_TOKEN.encode_utf16().count();
        let mut kept =
            Vec::with_capacity(non_local.len() + extended.len() + usize::from(has_local));
        let mut used_units = 0usize;
        let reserved_local = if has_local {
            // Reserve `;<local>` if we keep at least one non-local entry.
            1 + local_len
        } else {
            0
        };

        for entry in non_local {
            let entry_units = entry.encode_utf16().count();
            let sep_units = usize::from(!kept.is_empty());
            if used_units + sep_units + entry_units + reserved_local <= WINDOWS_MAX_BYPASS_CHARS {
                used_units += sep_units + entry_units;
                kept.push(entry);
            } else {
                self.dropped.push(entry);
            }
        }

        if !extended.is_empty() {
            let mut ext_units = 0usize;
            for (idx, entry) in extended.iter().enumerate() {
                let sep_units = usize::from(!kept.is_empty() || idx > 0);
                ext_units += sep_units + entry.encode_utf16().count();
            }
            if used_units + ext_units + reserved_local <= WINDOWS_MAX_BYPASS_CHARS {
                used_units += ext_units;
                kept.extend(extended);
            } else {
                self.extended_defaults_omitted = true;
                self.dropped.push(WINDOWS_EXTENDED_DEFAULT_LABEL.to_owned());
            }
        }

        if has_local {
            let sep_units = usize::from(!kept.is_empty());
            if used_units + sep_units + local_len <= WINDOWS_MAX_BYPASS_CHARS {
                kept.push(LOCAL_TOKEN.to_owned());
            } else {
                self.dropped.push(LOCAL_TOKEN.to_owned());
            }
        }

        self.entries = kept;
        self
    }

    /// Lowercased, sorted entry set used for order- and case-insensitive drift comparison.
    fn comparable(&self) -> Vec<String> {
        let set: BTreeSet<String> = self
            .entries
            .iter()
            .map(|entry| entry.to_ascii_lowercase())
            .collect();
        set.into_iter().collect()
    }
}

/// Normalizes one bypass token into WinINET `ProxyOverride` syntax.
///
/// WinINET `InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION)` rejects the *whole*
/// bypass list with `ERROR_INVALID_PARAMETER` (os error 87) when any entry is an unbracketed IPv6
/// literal (`::1`, `fe80::1`), contains a CIDR prefix (`192.168.0.0/16`, `fe80::/10`), or carries a
/// non-numeric port (`*:*`). Accepted forms are host names and wildcards (`localhost`, `*.local`,
/// `127.*`), `host:port`, bracketed IPv6 (`[::1]`, `[fe80::*]`, `[::1]:8080`), optional
/// `scheme://` prefixes, and special tokens such as `<local>`.
///
/// Returns the WinINET-compatible entries (bare IPv6 bracketed; IPv4 CIDR expanded to the exact
/// octet wildcards it covers, e.g. `10.0.0.0/8` → `10.*`, `172.16.0.0/12` → `172.16.*`…`172.31.*`),
/// or `None` when the token cannot be expressed and must be dropped.
pub(crate) fn normalize_windows_bypass_entry(token: &str) -> Option<Vec<String>> {
    let token = token.trim();
    let (scheme, host) = match token.split_once("://") {
        Some((scheme, rest)) if is_bypass_scheme(scheme) => (Some(scheme), rest),
        Some(_) => return None,
        None => (None, token),
    };

    let hosts = match host.split_once('/') {
        Some((addr, prefix)) => ipv4_cidr_to_wildcards(addr, prefix)?,
        None => vec![normalize_windows_bypass_host(host)?],
    };

    Some(match scheme {
        Some(scheme) => hosts
            .into_iter()
            .map(|host| format!("{scheme}://{host}"))
            .collect(),
        None => hosts,
    })
}

fn is_bypass_scheme(scheme: &str) -> bool {
    !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric())
}

fn is_ipv6_pattern(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '*'))
}

fn is_port(value: &str) -> bool {
    value.parse::<u16>().is_ok()
}

fn normalize_windows_bypass_host(host: &str) -> Option<String> {
    if host.is_empty() {
        return None;
    }
    if let Some(rest) = host.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        let port_ok = after.is_empty() || after.strip_prefix(':').is_some_and(is_port);
        return (is_ipv6_pattern(inner) && port_ok).then(|| host.to_owned());
    }
    match host.split_once(':') {
        None => Some(host.to_owned()),
        Some((name, port)) if !port.contains(':') => {
            (!name.is_empty() && is_port(port)).then(|| host.to_owned())
        }
        Some(_) => is_ipv6_pattern(host).then(|| format!("[{host}]")),
    }
}

/// Expands an IPv4 CIDR into the exact set of WinINET octet wildcards it covers.
fn ipv4_cidr_to_wildcards(addr: &str, prefix: &str) -> Option<Vec<String>> {
    let ip: std::net::Ipv4Addr = addr.parse().ok()?;
    let prefix: u32 = prefix.parse().ok().filter(|p| (1..=32).contains(p))?;
    let fixed_octets = prefix.div_ceil(8);
    let count = 1u32 << (fixed_octets * 8 - prefix);
    if count > MAX_CIDR_WILDCARDS {
        return None;
    }

    let network = u32::from(ip) & (u32::MAX << (32 - prefix));
    let step_shift = 32 - fixed_octets * 8;
    let wildcards = (0..count)
        .map(|index| {
            let octets = std::net::Ipv4Addr::from(network + (index << step_shift)).octets();
            let fixed = octets[..fixed_octets as usize]
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(".");
            if fixed_octets == 4 {
                fixed
            } else {
                format!("{fixed}.*")
            }
        })
        .collect();
    Some(wildcards)
}

/// Resolves a raw Windows bypass string into WinINET-compatible entries (with `<local>` last and
/// total length <= [`WINDOWS_MAX_BYPASS_CHARS`]) plus dropped tokens.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn sanitize_windows_bypass_list(raw: &str) -> ResolvedBypass {
    ResolvedBypass::collect([raw], normalize_windows_bypass_entry).finalize_windows()
}

/// Platform bypass syntax: WinINET rules on Windows; macOS `networksetup` and Linux GNOME/KDE
/// accept CIDR and bare IPv6, so tokens are kept verbatim there.
fn normalize_platform_bypass_entry(token: &str) -> Option<Vec<String>> {
    if cfg!(windows) {
        normalize_windows_bypass_entry(token)
    } else {
        Some(vec![token.trim().to_owned()])
    }
}

fn resolve_platform_bypass<'a>(items: impl IntoIterator<Item = &'a str>) -> ResolvedBypass {
    let resolved = ResolvedBypass::collect(items, normalize_platform_bypass_entry);
    if cfg!(windows) {
        resolved.finalize_windows()
    } else {
        resolved
    }
}

fn resolve_windows_with_extended<'a>(
    primary_items: impl IntoIterator<Item = &'a str>,
    extended_items: impl IntoIterator<Item = &'a str>,
) -> ResolvedBypass {
    let mut seen = HashSet::new();
    let primary =
        ResolvedBypass::collect_with_seen(primary_items, normalize_windows_bypass_entry, &mut seen);
    let extended = ResolvedBypass::collect_with_seen(
        extended_items,
        normalize_windows_bypass_entry,
        &mut seen,
    );
    primary.finalize_windows_with_extended(extended.entries)
}

/// Resolves the effective system proxy bypass list by optionally merging
/// [`default_sysproxy_bypass_core`] / [`default_sysproxy_bypass_extended`] with `custom` entries,
/// splitting on `;` / `,` / whitespace, applying platform syntax rules (on Windows: bracketing
/// bare IPv6, expanding IPv4 CIDR to octet wildcards, enforcing the 2000 UTF-16 code unit budget
/// in `core -> custom -> extended -> <local>` priority order, and dropping inexpressible or
/// overflow tokens), and deduplicating case-insensitively in order.
///
/// Callers should surface [`ResolvedBypass::dropped`] to the user as a warning.
pub fn resolve_sysproxy_bypass(custom: &[String], use_default_bypass: bool) -> ResolvedBypass {
    if !use_default_bypass {
        return resolve_platform_bypass(custom.iter().map(String::as_str));
    }

    let core = default_sysproxy_bypass_core();
    let extended = default_sysproxy_bypass_extended();
    if cfg!(windows) && !extended.is_empty() {
        resolve_windows_with_extended(
            core.iter().chain(custom).map(String::as_str),
            extended.iter().map(String::as_str),
        )
    } else {
        resolve_platform_bypass(
            core.iter()
                .chain(extended.iter())
                .chain(custom)
                .map(String::as_str),
        )
    }
}

/// Returns the entries of [`resolve_sysproxy_bypass`]; inexpressible tokens are dropped (use
/// [`resolve_sysproxy_bypass`] to report them).
pub fn effective_sysproxy_bypass(custom: &[String], use_default_bypass: bool) -> Vec<String> {
    resolve_sysproxy_bypass(custom, use_default_bypass).entries
}

/// Joins `bypass` entries using the current platform's separator (`;` on Windows, `,` on Unix),
/// applying platform syntax rules and deduplicating case-insensitively in order.
pub fn join_bypass_list(bypass: &[String]) -> String {
    resolve_platform_bypass(bypass.iter().map(String::as_str))
        .entries
        .join(crate::platform::SYSPROXY_BYPASS_SEPARATOR)
}

/// Splits and normalizes a raw OS bypass string into a sorted, deduplicated lowercase list
/// suitable for drift comparison across separator/casing variations.
pub fn normalize_bypass_entries(raw: &str) -> Vec<String> {
    resolve_platform_bypass([raw]).comparable()
}

fn normalize_bypass_slice(entries: &[String]) -> Vec<String> {
    resolve_platform_bypass(entries.iter().map(String::as_str)).comparable()
}

fn normalize_host_for_compare(host: &str) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.to_ascii_lowercase()
}

/// Parsed representation of a raw OS `ProxyServer` string (for example `127.0.0.1:7897`,
/// `localhost:7890`, `http://127.0.0.1:7897`, or `http=127.0.0.1:7890;https=127.0.0.1:7890`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedProxyServer {
    /// Parsed hostname or IP address (empty if unavailable).
    pub host: String,
    /// Parsed TCP port (`0` if unavailable).
    pub port: u16,
    /// Original raw server string preserved for lossless restoration when the format is
    /// non-canonical (per-protocol list, scheme-prefixed, or port-less).
    pub raw_server: Option<String>,
}

/// Parses a raw OS proxy server string without ever failing on empty, hostname, scheme-prefixed,
/// per-protocol (`http=...;https=...`), IPv6, or malformed inputs.
pub fn parse_proxy_server(raw: &str) -> ParsedProxyServer {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == ":0" {
        return ParsedProxyServer::default();
    }

    // Per-protocol WinINET format: `http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891`
    if trimmed.contains('=') {
        let mut preferred: Option<&str> = None;
        let mut fallback: Option<&str> = None;
        for part in trimmed.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((proto, addr)) = part.split_once('=') {
                let proto_lc = proto.trim().to_ascii_lowercase();
                let addr = addr.trim();
                if addr.is_empty() {
                    continue;
                }
                if proto_lc == "http" {
                    preferred = Some(addr);
                    break;
                }
                if proto_lc == "https" && preferred.is_none() {
                    preferred = Some(addr);
                } else if fallback.is_none() {
                    fallback = Some(addr);
                }
            } else if fallback.is_none() {
                fallback = Some(part);
            }
        }

        let target = preferred.or(fallback).unwrap_or("");
        let (host, port) = parse_single_host_port(target);
        return ParsedProxyServer {
            host,
            port,
            raw_server: Some(trimmed.to_owned()),
        };
    }

    let has_scheme = trimmed.contains("://");
    let (host, port) = parse_single_host_port(trimmed);
    let preserve_raw = has_scheme || host.is_empty() || port == 0;

    ParsedProxyServer {
        host,
        port,
        raw_server: preserve_raw.then(|| trimmed.to_owned()),
    }
}

fn parse_single_host_port(input: &str) -> (String, u16) {
    let mut s = input.trim();
    if s.is_empty() || s == ":0" {
        return (String::new(), 0);
    }

    // Strip optional scheme (`http://`, `https://`, `socks5://`, etc.)
    if let Some((_scheme, rest)) = s.split_once("://") {
        s = rest.trim();
    }
    // Strip optional trailing path/query (`127.0.0.1:7897/`)
    if let Some((authority, _path)) = s.split_once('/') {
        s = authority.trim();
    }
    // Strip optional credentials (`user:pass@host:port`)
    if let Some((_userinfo, hostport)) = s.rsplit_once('@') {
        s = hostport.trim();
    }
    if s.is_empty() {
        return (String::new(), 0);
    }

    // Bracketed IPv6: `[::1]:7897` or `[::1]`
    if let Some(rest) = s.strip_prefix('[') {
        if let Some((ipv6, after_bracket)) = rest.split_once(']') {
            let host = ipv6.trim().to_owned();
            if let Some(port_str) = after_bracket.strip_prefix(':')
                && let Ok(port) = port_str.trim().parse::<u16>()
            {
                return (host, port);
            }
            return (host, 0);
        }
        return (s.to_owned(), 0);
    }

    // Standard `host:port` (exactly one colon; bare unbracketed IPv6 has multiple colons).
    if let Some((host_part, port_part)) = s.rsplit_once(':')
        && !host_part.contains(':')
    {
        let host = host_part.trim();
        if let Ok(port) = port_part.trim().parse::<u16>() {
            if host.is_empty() && port == 0 {
                return (String::new(), 0);
            }
            return (host.to_owned(), port);
        }
    }

    (s.to_owned(), 0)
}

/// Formats `state` into a Windows/OS `ProxyServer` string, preserving `raw_server` when present
/// and returning an empty string (never `":0"`) when host or port is unset.
pub fn format_proxy_server(state: &SystemProxyState) -> String {
    if let Some(raw) = state.raw_server.as_deref() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != ":0" {
            return trimmed.to_owned();
        }
    }

    let host = state.host.trim();
    if host.is_empty() || state.port == 0 {
        return String::new();
    }

    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", state.port)
    } else {
        format!("{host}:{}", state.port)
    }
}

/// Serializable snapshot of host OS proxy configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemProxySnapshot {
    /// Whether the OS system proxy is enabled.
    pub enable: bool,
    /// Proxy hostname or IP address.
    pub host: String,
    /// Proxy listening port.
    pub port: u16,
    /// Comma- or semicolon-separated proxy bypass list.
    pub bypass: String,
}

impl SystemProxySnapshot {
    /// Returns `true` when this snapshot matches the desired Verve takeover (`enable == true`,
    /// matching host/port, and matching normalized bypass list).
    pub fn matches_takeover(&self, host: &str, port: u16, bypass: &[String]) -> bool {
        self.enable
            && normalize_host_for_compare(&self.host) == normalize_host_for_compare(host)
            && self.port == port
            && normalize_bypass_entries(&self.bypass) == normalize_bypass_slice(bypass)
    }
}

/// Per-connection proxy state (for example a Windows RAS/VPN dial-up connection) stored inside
/// [`SystemProxyState::connections`] so each corporate VPN entry's own PAC/proxy configuration
/// can be restored independently of the default LAN connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemProxyConnectionState {
    /// Whether the manual OS system proxy (`PROXY_TYPE_PROXY`) is enabled on this connection.
    pub enable: bool,
    /// Parsed proxy hostname or IP address.
    pub host: String,
    /// Parsed proxy listening port (`0` when unset).
    pub port: u16,
    /// Platform-formatted proxy bypass list.
    pub bypass: String,
    /// Optional raw `ProxyServer` string preserved losslessly for restoration.
    #[serde(default)]
    pub raw_server: Option<String>,
    /// Active PAC script URL (`AutoConfigURL`) if `PROXY_TYPE_AUTO_PROXY_URL` is set.
    #[serde(default)]
    pub auto_config_url: Option<String>,
    /// Whether automatic proxy discovery (`PROXY_TYPE_AUTO_DETECT` / WPAD) is enabled.
    #[serde(default)]
    pub auto_detect: bool,
}

impl SystemProxyConnectionState {
    /// Returns `true` when a PAC auto-config URL is currently active on this connection.
    pub fn has_active_pac(&self) -> bool {
        self.auto_config_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty())
    }

    /// Returns `true` when this connection's proxy state matches Verve's manual proxy takeover.
    pub fn matches_takeover(&self, host: &str, port: u16, bypass: &[String]) -> bool {
        self.drift_reason(host, port, bypass).is_none()
    }

    /// Returns a concise diagnostic string describing why this connection drifted from Verve's
    /// takeover target, or `None` when it matches.
    pub fn drift_reason(&self, host: &str, port: u16, bypass: &[String]) -> Option<&'static str> {
        if !self.enable {
            return Some("disabled");
        }
        if self.has_active_pac() {
            return Some("pac");
        }
        if self.auto_detect {
            return Some("auto_detect");
        }
        if self.raw_server.is_some() {
            return Some("raw_server");
        }
        if normalize_host_for_compare(&self.host) != normalize_host_for_compare(host)
            || self.port != port
        {
            return Some("endpoint");
        }
        if normalize_bypass_entries(&self.bypass) != normalize_bypass_slice(bypass) {
            return Some("bypass");
        }
        None
    }

    /// Converts this connection state into a [`SystemProxyState`] (with empty `connections`).
    pub fn to_state(&self) -> SystemProxyState {
        SystemProxyState {
            enable: self.enable,
            host: self.host.clone(),
            port: self.port,
            bypass: self.bypass.clone(),
            raw_server: self.raw_server.clone(),
            auto_config_url: self.auto_config_url.clone(),
            auto_detect: self.auto_detect,
            connections: BTreeMap::new(),
        }
    }

    /// Extracts the connection-level fields from a [`SystemProxyState`].
    pub fn from_state(state: &SystemProxyState) -> Self {
        Self {
            enable: state.enable,
            host: state.host.clone(),
            port: state.port,
            bypass: state.bypass.clone(),
            raw_server: state.raw_server.clone(),
            auto_config_url: state.auto_config_url.clone(),
            auto_detect: state.auto_detect,
        }
    }
}

/// Extended OS system proxy state preserving Windows PAC (`AutoConfigURL`), `AutoDetect`,
/// non-canonical `ProxyServer` formats (such as per-protocol `http=...;https=...`), and
/// per-connection RAS/VPN dial-up proxy configurations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemProxyState {
    /// Whether the manual OS system proxy (`PROXY_TYPE_PROXY`) is enabled.
    pub enable: bool,
    /// Parsed proxy hostname or IP address.
    pub host: String,
    /// Parsed proxy listening port (`0` when unset).
    pub port: u16,
    /// Platform-formatted proxy bypass list.
    pub bypass: String,
    /// Optional raw `ProxyServer` string preserved losslessly for restoration.
    #[serde(default)]
    pub raw_server: Option<String>,
    /// Active PAC script URL (`AutoConfigURL`) if `PROXY_TYPE_AUTO_PROXY_URL` is set.
    #[serde(default)]
    pub auto_config_url: Option<String>,
    /// Whether automatic proxy discovery (`PROXY_TYPE_AUTO_DETECT` / WPAD) is enabled.
    #[serde(default)]
    pub auto_detect: bool,
    /// Per-connection (e.g. Windows RAS/VPN dial-up) proxy states captured alongside the default
    /// LAN state so each VPN connection's pre-takeover PAC/proxy is restored without clobbering.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, SystemProxyConnectionState>,
}

impl SystemProxyState {
    /// Converts a basic [`SystemProxySnapshot`] into a [`SystemProxyState`].
    pub fn from_snapshot(snapshot: SystemProxySnapshot) -> Self {
        Self {
            enable: snapshot.enable,
            host: snapshot.host,
            port: snapshot.port,
            bypass: snapshot.bypass,
            raw_server: None,
            auto_config_url: None,
            auto_detect: false,
            connections: BTreeMap::new(),
        }
    }

    /// Projects this extended state down to a basic [`SystemProxySnapshot`].
    pub fn to_snapshot(&self) -> SystemProxySnapshot {
        SystemProxySnapshot {
            enable: self.enable,
            host: self.host.clone(),
            port: self.port,
            bypass: self.bypass.clone(),
        }
    }

    /// Returns `true` when a PAC auto-config URL is currently active.
    pub fn has_active_pac(&self) -> bool {
        self.auto_config_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty())
    }

    /// Returns `true` when this OS proxy state (default LAN plus every enumerated RAS/VPN
    /// connection) matches Verve's manual proxy takeover (manual proxy enabled on `host:port`,
    /// matching normalized bypass list, no conflicting PAC or AutoDetect, and no per-protocol raw
    /// override).
    pub fn matches_takeover(&self, host: &str, port: u16, bypass: &[String]) -> bool {
        self.drift_reason(host, port, bypass).is_none()
    }

    /// PAC takeover ignores dormant manual fields and requires both competing flags off.
    pub fn matches_pac(&self, url: &str) -> bool {
        !self.enable && !self.auto_detect && self.auto_config_url.as_deref() == Some(url)
    }

    /// Identify drift without exposing script URLs or query parameters.
    pub fn pac_drift_reason(&self, url: &str) -> Option<String> {
        if !self.matches_pac(url) {
            return Some("lan:pac".into());
        }
        self.connections
            .iter()
            .find(|(_, conn)| {
                conn.enable || conn.auto_detect || conn.auto_config_url.as_deref() != Some(url)
            })
            .map(|(name, _)| format!("ras({name}):pac"))
    }

    /// Returns a concise diagnostic string describing which field or connection drifted from
    /// Verve's takeover target, or `None` when LAN and all active RAS connections match.
    pub fn drift_reason(&self, host: &str, port: u16, bypass: &[String]) -> Option<String> {
        if let Some(reason) =
            SystemProxyConnectionState::from_state(self).drift_reason(host, port, bypass)
        {
            return Some(format!("lan:{reason}"));
        }
        for (name, conn) in &self.connections {
            if let Some(reason) = conn.drift_reason(host, port, bypass) {
                return Some(format!("ras({name}):{reason}"));
            }
        }
        None
    }
}

/// Persisted crash-recovery marker written before applying proxy takeover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverMarker {
    /// Original host proxy configuration captured before takeover.
    pub original: SystemProxySnapshot,
    /// Proxy host applied during takeover.
    pub takeover_host: String,
    /// Proxy port applied during takeover.
    pub takeover_port: u16,
    /// Extended pre-takeover OS proxy state (including Windows PAC, AutoDetect, and raw server).
    #[serde(default)]
    pub original_detailed: Option<SystemProxyState>,
    /// Joined bypass string applied during takeover.
    #[serde(default)]
    pub takeover_bypass: Option<String>,
    /// Expected external PAC. Older markers describe fixed endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_pac_url: Option<String>,
    /// Owned LAN state before an interrupted switch between targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching_from: Option<SystemProxyConnectionState>,
}

impl TakeoverMarker {
    /// Returns `true` when the live OS proxy `current` still points at this marker's takeover
    /// endpoint or the previous owned state during an interrupted switch.
    pub fn is_live_takeover(&self, current: &SystemProxyState) -> bool {
        if self
            .switching_from
            .as_ref()
            .is_some_and(|old| *old == SystemProxyConnectionState::from_state(current))
        {
            return true;
        }
        if let Some(url) = &self.takeover_pac_url {
            return current.matches_pac(url);
        }
        current.enable
            && !current.has_active_pac()
            && normalize_host_for_compare(&current.host)
                == normalize_host_for_compare(&self.takeover_host)
            && current.port == self.takeover_port
    }

    /// Returns the richest available pre-takeover OS proxy state for clean restoration.
    pub fn original_state(&self) -> SystemProxyState {
        self.original_detailed
            .clone()
            .unwrap_or_else(|| SystemProxyState::from_snapshot(self.original.clone()))
    }
}

/// Platform abstraction for reading and applying OS system proxy settings.
pub trait SystemProxyBackend: Send + Sync {
    /// Reads the current host OS proxy configuration.
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError>;

    /// Applies `snapshot` to the host OS proxy configuration.
    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError>;

    /// Reads the extended host OS proxy configuration (including PAC, AutoDetect, and raw server).
    fn get_detailed(&self) -> Result<SystemProxyState, SysError> {
        Ok(SystemProxyState::from_snapshot(self.get_current()?))
    }

    /// Applies an extended [`SystemProxyState`] to the host OS proxy configuration.
    fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
        self.apply(&state.to_snapshot())
    }
}

/// Production [`SystemProxyBackend`] backed by native WinINET (`InternetQueryOptionW` /
/// `InternetSetOptionW` + `RasEnumEntriesW`) on Windows and `sysproxy` on macOS/Linux.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsSystemProxyBackend;

impl SystemProxyBackend for OsSystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        #[cfg(windows)]
        {
            crate::platform::sysproxy::get_current_detailed().map(|state| state.to_snapshot())
        }
        #[cfg(target_os = "linux")]
        {
            crate::platform::sysproxy::get_current_detailed().map(|state| state.to_snapshot())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let current = sysproxy::Sysproxy::get_system_proxy()
                .map_err(|err| SysError::Proxy(err.to_string()))?;
            Ok(SystemProxySnapshot {
                enable: current.enable,
                host: current.host,
                port: current.port,
                bypass: current.bypass,
            })
        }
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        #[cfg(windows)]
        {
            let state = SystemProxyState::from_snapshot(snapshot.clone());
            crate::platform::sysproxy::apply_detailed(&state)
        }
        #[cfg(target_os = "linux")]
        {
            let state = SystemProxyState::from_snapshot(snapshot.clone());
            crate::platform::sysproxy::apply_detailed(&state)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let target = sysproxy::Sysproxy {
                enable: snapshot.enable,
                host: snapshot.host.clone(),
                port: snapshot.port,
                bypass: snapshot.bypass.clone(),
            };
            target
                .set_system_proxy()
                .map_err(|err| SysError::Proxy(err.to_string()))
        }
    }

    fn get_detailed(&self) -> Result<SystemProxyState, SysError> {
        #[cfg(windows)]
        {
            crate::platform::sysproxy::get_current_detailed()
        }
        #[cfg(target_os = "linux")]
        {
            crate::platform::sysproxy::get_current_detailed()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Ok(SystemProxyState::from_snapshot(self.get_current()?))
        }
    }

    fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
        #[cfg(windows)]
        {
            crate::platform::sysproxy::apply_detailed(state)
        }
        #[cfg(target_os = "linux")]
        {
            crate::platform::sysproxy::apply_detailed(state)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            self.apply(&state.to_snapshot())
        }
    }
}

/// In-memory [`SystemProxyBackend`] for deterministic unit and integration testing.
///
/// Using this backend guarantees tests never mutate the developer or CI runner's host OS proxy.
#[derive(Debug, Clone, Default)]
pub struct InMemorySystemProxyBackend {
    state: Arc<Mutex<SystemProxyState>>,
}

impl InMemorySystemProxyBackend {
    /// Creates an in-memory backend seeded with `initial` proxy snapshot.
    pub fn new(initial: SystemProxySnapshot) -> Self {
        Self::new_detailed(SystemProxyState::from_snapshot(initial))
    }

    /// Creates an in-memory backend seeded with an extended [`SystemProxyState`] (including PAC/AutoDetect).
    pub fn new_detailed(initial: SystemProxyState) -> Self {
        Self {
            state: Arc::new(Mutex::new(initial)),
        }
    }

    /// Returns a cloned copy of the current in-memory proxy snapshot.
    pub fn snapshot(&self) -> SystemProxySnapshot {
        self.detailed_snapshot().to_snapshot()
    }

    /// Returns a cloned copy of the current extended in-memory proxy state.
    pub fn detailed_snapshot(&self) -> SystemProxyState {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl SystemProxyBackend for InMemorySystemProxyBackend {
    fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
        Ok(self.snapshot())
    }

    fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) =
            SystemProxyState::from_snapshot(snapshot.clone());
        Ok(())
    }

    fn get_detailed(&self) -> Result<SystemProxyState, SysError> {
        Ok(self.detailed_snapshot())
    }

    fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = state.clone();
        Ok(())
    }
}

/// Manages system proxy takeover, drift detection, and crash self-healing via an atomic disk marker.
#[derive(Debug, Clone)]
pub struct SystemProxyManager<B: SystemProxyBackend = OsSystemProxyBackend> {
    backend: B,
    marker_path: PathBuf,
}

impl<B: SystemProxyBackend + Default> SystemProxyManager<B> {
    /// Creates a manager using `B::default()` and storing its marker in `runtime_dir`.
    pub fn new(runtime_dir: impl AsRef<Path>) -> Self {
        Self::with_backend(runtime_dir, B::default())
    }
}

#[cfg(windows)]
impl SystemProxyManager<OsSystemProxyBackend> {
    /// Recover the current user's proxy during installer maintenance.
    /// A user-owned marker cannot authorize an elevated write to machine policy.
    pub fn recover_for_maintenance(&self) -> Result<(), SysError> {
        if !self.marker_path.try_exists()? {
            return Ok(());
        }
        if !crate::platform::sysproxy::is_proxy_settings_per_user() {
            return Err(SysError::Proxy(
                "machine-wide proxy policy requires a normal app exit".into(),
            ));
        }
        self.heal_if_crashed().map(|_| ())
    }
}

impl<B: SystemProxyBackend> SystemProxyManager<B> {
    /// Creates a manager backed by `backend` and storing its marker in `runtime_dir`.
    pub fn with_backend(runtime_dir: impl AsRef<Path>, backend: B) -> Self {
        Self {
            backend,
            marker_path: runtime_dir.as_ref().join(TAKEOVER_MARKER_FILE),
        }
    }

    /// Returns the path to the crash-recovery takeover marker file.
    pub fn marker_path(&self) -> &Path {
        &self.marker_path
    }

    /// Returns a reference to the underlying proxy backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Enables system proxy takeover for `host:port` with `bypass` entries.
    ///
    /// Bypass entries the platform cannot express (for example CIDR or bare IPv6 on Windows) are
    /// dropped with a warning instead of failing the whole takeover.
    ///
    /// Reads the current system proxy (including PAC / AutoDetect / raw server on Windows) and
    /// atomically writes the takeover marker file *before* applying the new proxy configuration.
    /// The takeover is transactional: if `backend.apply_detailed()` fails, the OS proxy is rolled
    /// back to the state read before the attempt (only when the failed write changed it), and the
    /// marker is reverted to its previous content. A freshly created marker is kept only when the
    /// rollback itself fails, so a later `disable()` or startup heal can still restore the original.
    /// Corrupted marker JSON is recovered gracefully instead of permanently blocking future
    /// enable/disable operations.
    pub fn enable(&self, host: &str, port: u16, bypass: &[String]) -> Result<(), SysError> {
        let resolved = resolve_platform_bypass(bypass.iter().map(String::as_str));
        if !resolved.dropped.is_empty() {
            tracing::warn!(
                dropped = ?resolved.dropped,
                "ignoring system proxy bypass entries the host OS proxy settings cannot express"
            );
        }
        let bypass_joined = resolved
            .entries
            .join(crate::platform::SYSPROXY_BYPASS_SEPARATOR);

        self.take_over(SystemProxyState {
            enable: true,
            host: host.into(),
            port,
            bypass: bypass_joined,
            ..Default::default()
        })
    }

    /// Install an external PAC instead of a fixed endpoint.
    pub fn enable_pac(&self, url: &str) -> Result<(), SysError> {
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(SysError::Proxy("invalid PAC URL".into()));
        }
        self.take_over(SystemProxyState {
            auto_config_url: Some(url.into()),
            ..Default::default()
        })
    }

    fn take_over(&self, desired: SystemProxyState) -> Result<(), SysError> {
        let before = self.backend.get_detailed()?;
        let previous_marker = self.read_marker_lenient()?;
        let mut original = previous_marker
            .as_ref()
            .map_or_else(|| before.clone(), TakeoverMarker::original_state);
        // Capture VPNs that appeared after the initial takeover before touching them.
        for (name, conn) in &before.connections {
            if !previous_marker
                .as_ref()
                .is_some_and(|m| m.is_live_takeover(&conn.to_state()))
            {
                original
                    .connections
                    .entry(name.clone())
                    .or_insert_with(|| conn.clone());
            }
        }
        let mut marker = TakeoverMarker {
            original: original.to_snapshot(),
            takeover_host: desired.host.clone(),
            takeover_port: desired.port,
            original_detailed: Some(original),
            takeover_bypass: desired.enable.then(|| desired.bypass.clone()),
            takeover_pac_url: desired.auto_config_url.clone(),
            switching_from: None,
        };
        if previous_marker
            .as_ref()
            .is_some_and(|old| old.is_live_takeover(&before))
            && !marker.is_live_takeover(&before)
        {
            marker.switching_from = Some(SystemProxyConnectionState::from_state(&before));
        }
        self.write_marker_atomic(&marker)?;
        let mut apply = || {
            self.backend.apply_detailed(&desired)?;
            if let Some(url) = &desired.auto_config_url
                && !self.backend.get_detailed()?.matches_pac(url)
            {
                return Err(SysError::Proxy("PAC readback mismatch".into()));
            }
            if marker.switching_from.take().is_some() {
                self.write_marker_atomic(&marker)?;
            }
            Ok(())
        };
        if let Err(err) = apply() {
            self.roll_back_failed_enable(&before, previous_marker.as_ref());
            return Err(err);
        }
        Ok(())
    }

    /// Restores the OS proxy to `before` and reverts the marker after a failed takeover apply.
    fn roll_back_failed_enable(
        &self,
        before: &SystemProxyState,
        previous_marker: Option<&TakeoverMarker>,
    ) {
        // A rejected write is normally atomic, so only rewrite the OS when it demonstrably changed;
        // re-applying an unchanged state could still lose entries the backend cannot round-trip.
        let os_restored = match self.backend.get_detailed() {
            Ok(current) if current == *before => true,
            _ => match self.backend.apply_detailed(before) {
                Ok(()) => {
                    tracing::warn!("rolled back partially applied system proxy takeover");
                    true
                }
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        "failed to roll back partially applied system proxy takeover"
                    );
                    false
                }
            },
        };

        let marker_result = match previous_marker {
            Some(previous) => self.write_marker_atomic(previous),
            None if os_restored => remove_file_if_exists(&self.marker_path).map_err(SysError::Io),
            // Keep the fresh marker: it holds the original state for a later disable or heal.
            None => Ok(()),
        };
        if let Err(err) = marker_result {
            tracing::error!(
                path = %self.marker_path.display(),
                error = %err,
                "failed to revert system proxy takeover marker after a failed apply"
            );
        }
    }

    /// Checks whether the live OS system proxy has drifted from Verve's desired takeover target
    /// (`enable`, `host`, `port`, normalized `bypass`, and absence of conflicting PAC/AutoDetect).
    ///
    /// Returns `Ok(true)` if drift is detected, or `Ok(false)` when the OS proxy matches.
    pub fn check_drift(&self, host: &str, port: u16, bypass: &[String]) -> Result<bool, SysError> {
        Ok(self.check_drift_reason(host, port, bypass)?.is_some())
    }

    /// Checks whether the live OS system proxy has drifted from Verve's desired takeover target,
    /// returning a concise diagnostic label (`Some("lan:bypass")`, `Some("ras(Corp):disabled")`,
    /// etc.) when drift is detected, or `Ok(None)` when the OS proxy matches.
    pub fn check_drift_reason(
        &self,
        host: &str,
        port: u16,
        bypass: &[String],
    ) -> Result<Option<String>, SysError> {
        let current = self.backend.get_detailed()?;
        Ok(current.drift_reason(host, port, bypass))
    }

    /// Verifies the live OS system proxy against `host:port` + `bypass` and re-applies takeover if
    /// drift is detected. Returns `Ok(true)` if the proxy was re-applied, or `Ok(false)` if it
    /// already matched.
    pub fn ensure_takeover(
        &self,
        host: &str,
        port: u16,
        bypass: &[String],
    ) -> Result<bool, SysError> {
        if self.check_drift(host, port, bypass)? {
            self.enable(host, port, bypass)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Restores the pre-takeover system proxy state (including PAC / AutoDetect / raw server)
    /// and removes the marker file.
    ///
    /// The original state is only written back while the live OS proxy still points at Verve's
    /// takeover endpoint. If the user or another application has since configured a different
    /// proxy, that newer setting is left untouched and only the marker is dropped.
    ///
    /// If the crash marker JSON on disk is corrupted, removes the corrupted marker and
    /// succeeds cleanly instead of permanently bricking system proxy control.
    pub fn disable(&self) -> Result<(), SysError> {
        let Some(marker) = self.read_marker_lenient()? else {
            return Ok(());
        };

        self.restore_owned(&marker)
    }

    fn restore_owned(&self, marker: &TakeoverMarker) -> Result<(), SysError> {
        let current = self.backend.get_detailed()?;
        let own_lan = marker.is_live_takeover(&current);
        let mut restore = marker.original_state();
        let mut changed = own_lan;
        if !own_lan {
            restore = SystemProxyState {
                connections: restore.connections,
                ..current.clone()
            };
        }
        for (name, conn) in current.connections {
            if marker.is_live_takeover(&conn.to_state()) {
                changed = true;
                restore.connections.entry(name).or_insert_with(|| {
                    SystemProxyConnectionState::from_state(&marker.original_state())
                });
            } else {
                restore.connections.insert(name, conn);
            }
        }
        if changed {
            self.backend.apply_detailed(&restore)?;
        }
        remove_file_if_exists(&self.marker_path)?;
        Ok(())
    }

    /// Checks for a stale takeover marker left by an unclean exit and restores the original proxy.
    ///
    /// Returns `Ok(true)` if a stale or corrupted marker was found and cleaned up, or `Ok(false)` otherwise.
    pub fn heal_if_crashed(&self) -> Result<bool, SysError> {
        if !self.marker_path.exists() {
            return Ok(false);
        }

        let Some(marker) = self.read_marker_lenient()? else {
            return Ok(true);
        };

        self.restore_owned(&marker)?;
        Ok(true)
    }

    /// Reads the takeover marker if present; if JSON is corrupted, logs a warning, removes the
    /// corrupted file, and returns `Ok(None)` so callers recover cleanly.
    fn read_marker_lenient(&self) -> Result<Option<TakeoverMarker>, SysError> {
        let raw = match std::fs::read(&self.marker_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(SysError::Io(err)),
        };

        match serde_json::from_slice::<TakeoverMarker>(&raw) {
            Ok(marker) => Ok(Some(marker)),
            Err(err) => {
                tracing::warn!(
                    path = %self.marker_path.display(),
                    error = %err,
                    "corrupted sysproxy crash marker detected; removing stale marker to recover"
                );
                remove_file_if_exists(&self.marker_path)?;
                Ok(None)
            }
        }
    }

    fn write_marker_atomic(&self, marker: &TakeoverMarker) -> Result<(), SysError> {
        let parent = self
            .marker_path
            .parent()
            .ok_or_else(|| std::io::Error::other("takeover marker path has no parent"))?;
        std::fs::create_dir_all(parent)?;

        let json = serde_json::to_vec_pretty(marker)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&json)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.marker_path).map_err(|err| err.error)?;
        Ok(())
    }
}

fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[derive(Debug, Clone, Copy)]
    enum ApplyFailure {
        /// The write is rejected and leaves the OS untouched (WinINET behaviour).
        Atomic,
        /// The write changes part of the OS state before failing.
        Partial,
    }

    /// In-memory backend whose next `apply_detailed` calls fail according to a script.
    #[derive(Clone, Default)]
    struct ScriptedBackend {
        inner: InMemorySystemProxyBackend,
        script: Arc<Mutex<std::collections::VecDeque<ApplyFailure>>>,
        applies: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl ScriptedBackend {
        fn new(initial: SystemProxyState) -> Self {
            Self {
                inner: InMemorySystemProxyBackend::new_detailed(initial),
                ..Default::default()
            }
        }

        fn fail_next(&self, failures: &[ApplyFailure]) {
            self.script.lock().unwrap().extend(failures.iter().copied());
        }

        fn applies(&self) -> usize {
            self.applies.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl SystemProxyBackend for ScriptedBackend {
        fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
            self.inner.get_current()
        }

        fn apply(&self, snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
            self.apply_detailed(&SystemProxyState::from_snapshot(snapshot.clone()))
        }

        fn get_detailed(&self) -> Result<SystemProxyState, SysError> {
            self.inner.get_detailed()
        }

        fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
            self.applies
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match self.script.lock().unwrap().pop_front() {
                None => self.inner.apply_detailed(state),
                Some(ApplyFailure::Atomic) => {
                    Err(SysError::Proxy("simulated rejected write".into()))
                }
                Some(ApplyFailure::Partial) => {
                    let mut half = self.inner.detailed_snapshot();
                    half.enable = state.enable;
                    half.host = state.host.clone();
                    half.port = state.port;
                    half.auto_config_url = None;
                    self.inner.apply_detailed(&half)?;
                    Err(SysError::Proxy("simulated partial write".into()))
                }
            }
        }
    }

    fn corp_original() -> SystemProxyState {
        SystemProxyState {
            enable: true,
            host: "corp-proxy.internal".into(),
            port: 3128,
            bypass: "*.internal".into(),
            raw_server: None,
            auto_config_url: Some("http://corp.local/proxy.pac".into()),
            auto_detect: true,
            connections: BTreeMap::new(),
        }
    }

    fn read_marker(manager: &SystemProxyManager<ScriptedBackend>) -> TakeoverMarker {
        serde_json::from_slice(&std::fs::read(manager.marker_path()).unwrap()).unwrap()
    }

    #[test]
    fn fixed_proxy_heal_checks_lan_and_each_vpn_independently() {
        let dir = TempDir::new().unwrap();
        let mut original = corp_original();
        let vpn = SystemProxyConnectionState {
            auto_detect: true,
            ..Default::default()
        };
        original.connections.insert("vpn".into(), vpn.clone());
        let backend = InMemorySystemProxyBackend::new_detailed(original);
        let manager = SystemProxyManager::with_backend(dir.path(), backend.clone());
        manager.enable("127.0.0.1", 7897, &[]).unwrap();
        let owned = SystemProxyConnectionState::from_state(&backend.detailed_snapshot());
        let mut current = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7898,
            ..Default::default()
        };
        current.connections.insert("vpn".into(), owned);
        current.connections.insert(
            "other".into(),
            SystemProxyConnectionState::from_state(&current),
        );
        backend.apply_detailed(&current).unwrap();
        assert!(manager.heal_if_crashed().unwrap());
        current.connections.insert("vpn".into(), vpn);
        assert_eq!(backend.detailed_snapshot(), current);
        assert!(!manager.heal_if_crashed().unwrap());
    }

    #[test]
    fn pac_heal_preserves_foreign_lan_and_restores_owned_vpn() {
        let dir = TempDir::new().unwrap();
        let mut original = corp_original();
        let vpn = SystemProxyConnectionState {
            auto_detect: true,
            ..Default::default()
        };
        original.connections.insert("vpn".into(), vpn.clone());
        let backend = InMemorySystemProxyBackend::new_detailed(original);
        let manager = SystemProxyManager::with_backend(dir.path(), backend.clone());
        manager.enable_pac("https://example.org/pac").unwrap();
        let owned = SystemProxyConnectionState::from_state(&backend.detailed_snapshot());
        let mut foreign = SystemProxyState {
            auto_config_url: Some("https://other.example/pac".into()),
            ..Default::default()
        };
        foreign.connections.insert("vpn".into(), owned);
        backend.apply_detailed(&foreign).unwrap();
        assert!(manager.heal_if_crashed().unwrap());
        foreign.connections.insert("vpn".into(), vpn);
        assert_eq!(backend.detailed_snapshot(), foreign);
    }

    #[test]
    fn pac_switch_rollback_crash_and_foreign_ownership() {
        let dir = TempDir::new().unwrap();
        let backend = ScriptedBackend::new(corp_original());
        let manager = SystemProxyManager::with_backend(dir.path(), backend.clone());
        let url = "https://proxy.example/rules.pac";
        manager.enable("127.0.0.1", 7897, &[]).unwrap();
        let fixed = backend.inner.detailed_snapshot();
        let old = read_marker(&manager);
        backend.fail_next(&[ApplyFailure::Partial]);
        assert!(manager.enable_pac(url).is_err());
        assert_eq!(backend.inner.detailed_snapshot(), fixed);
        assert_eq!(read_marker(&manager), old);
        manager.enable_pac(url).unwrap();
        let mut active = backend.inner.detailed_snapshot();
        assert!(active.matches_pac(url));
        assert!(!active.enable && !active.auto_detect);
        assert!(active.pac_drift_reason(url).is_none());
        active
            .connections
            .insert("vpn".into(), SystemProxyConnectionState::from_state(&fixed));
        assert_eq!(
            active.pac_drift_reason(url).as_deref(),
            Some("ras(vpn):pac")
        );
        assert!(manager.heal_if_crashed().unwrap());
        assert_eq!(backend.inner.detailed_snapshot(), corp_original());
        manager.enable_pac(url).unwrap();
        let newer = SystemProxyState {
            auto_config_url: Some("https://new.example/pac".into()),
            ..Default::default()
        };
        backend.apply_detailed(&newer).unwrap();
        manager.disable().unwrap();
        assert_eq!(backend.inner.detailed_snapshot(), newer);
        assert!(!manager.marker_path().exists());
    }

    #[test]
    fn enable_rejected_atomically_leaves_os_untouched_and_removes_marker() {
        let tmp = TempDir::new().unwrap();
        let backend = ScriptedBackend::new(corp_original());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        backend.fail_next(&[ApplyFailure::Atomic]);

        let err = manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .expect_err("failing apply must propagate error");
        assert!(matches!(err, SysError::Proxy(_)));
        assert_eq!(backend.inner.detailed_snapshot(), corp_original());
        assert_eq!(
            backend.applies(),
            1,
            "unchanged OS state must not be rewritten"
        );
        assert!(
            !manager.marker_path().exists(),
            "stale crash marker must be removed when apply() fails"
        );
    }

    #[test]
    fn enable_partial_failure_rolls_back_original_proxy_and_pac() {
        let tmp = TempDir::new().unwrap();
        let backend = ScriptedBackend::new(corp_original());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        backend.fail_next(&[ApplyFailure::Partial]);

        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .expect_err("failing apply must propagate error");
        assert_eq!(backend.inner.detailed_snapshot(), corp_original());
        assert!(!manager.marker_path().exists());
    }

    #[test]
    fn enable_keeps_marker_when_rollback_fails_so_disable_can_restore_later() {
        let tmp = TempDir::new().unwrap();
        let backend = ScriptedBackend::new(corp_original());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        backend.fail_next(&[ApplyFailure::Partial, ApplyFailure::Atomic]);

        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .expect_err("failing apply must propagate error");
        assert_ne!(backend.inner.detailed_snapshot(), corp_original());
        assert_eq!(read_marker(&manager).original_state(), corp_original());

        manager.disable().unwrap();
        assert_eq!(backend.inner.detailed_snapshot(), corp_original());
        assert!(!manager.marker_path().exists());
    }

    #[test]
    fn failed_guard_reapply_restores_pre_attempt_state_and_keeps_original_marker() {
        let tmp = TempDir::new().unwrap();
        let backend = ScriptedBackend::new(corp_original());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        let bypass = vec!["localhost".to_owned()];
        manager.enable("127.0.0.1", 7897, &bypass).unwrap();
        let marker_before = read_marker(&manager);

        // Another app changes the proxy; the guard's re-apply then fails half-way.
        let drifted = SystemProxyState {
            enable: true,
            host: "10.0.0.2".into(),
            port: 9000,
            ..Default::default()
        };
        backend.inner.apply_detailed(&drifted).unwrap();
        backend.fail_next(&[ApplyFailure::Partial]);

        manager
            .ensure_takeover("127.0.0.1", 7897, &bypass)
            .expect_err("failing re-apply must propagate error");
        assert_eq!(backend.inner.detailed_snapshot(), drifted);
        assert_eq!(read_marker(&manager), marker_before);

        // The OS no longer points at Verve, so disabling keeps the other app's proxy.
        manager.disable().unwrap();
        assert_eq!(backend.inner.detailed_snapshot(), drifted);
        assert!(!manager.marker_path().exists());
    }

    #[test]
    fn parse_proxy_server_handles_empty_hostname_scheme_ipv6_and_per_protocol() {
        // Empty and bogus `:0` produce empty host/port and no raw_server.
        assert_eq!(parse_proxy_server(""), ParsedProxyServer::default());
        assert_eq!(parse_proxy_server("   "), ParsedProxyServer::default());
        assert_eq!(parse_proxy_server(":0"), ParsedProxyServer::default());

        // Standard IPv4:port.
        assert_eq!(
            parse_proxy_server("127.0.0.1:7897"),
            ParsedProxyServer {
                host: "127.0.0.1".into(),
                port: 7897,
                raw_server: None,
            }
        );

        // Hostname:port (previously broke sysproxy 0.3.0 SocketAddr::from_str!).
        assert_eq!(
            parse_proxy_server("localhost:7890"),
            ParsedProxyServer {
                host: "localhost".into(),
                port: 7890,
                raw_server: None,
            }
        );
        assert_eq!(
            parse_proxy_server("proxy.corp.local:8080"),
            ParsedProxyServer {
                host: "proxy.corp.local".into(),
                port: 8080,
                raw_server: None,
            }
        );

        // Scheme-prefixed proxy string preserves raw_server for lossless restore.
        assert_eq!(
            parse_proxy_server("http://127.0.0.1:7897/"),
            ParsedProxyServer {
                host: "127.0.0.1".into(),
                port: 7897,
                raw_server: Some("http://127.0.0.1:7897/".into()),
            }
        );

        // Per-protocol WinINET format preserves raw_server and prefers `http=`.
        let per_proto = "https=127.0.0.1:8443;http=127.0.0.1:7890;socks=127.0.0.1:7891";
        assert_eq!(
            parse_proxy_server(per_proto),
            ParsedProxyServer {
                host: "127.0.0.1".into(),
                port: 7890,
                raw_server: Some(per_proto.into()),
            }
        );

        // Bracketed IPv6:port.
        assert_eq!(
            parse_proxy_server("[::1]:7897"),
            ParsedProxyServer {
                host: "::1".into(),
                port: 7897,
                raw_server: None,
            }
        );

        // Port-less hostname never fails and preserves raw string.
        assert_eq!(
            parse_proxy_server("corp-proxy.internal"),
            ParsedProxyServer {
                host: "corp-proxy.internal".into(),
                port: 0,
                raw_server: Some("corp-proxy.internal".into()),
            }
        );
    }

    #[test]
    fn format_proxy_server_never_emits_colon_zero_for_empty_original() {
        assert_eq!(format_proxy_server(&SystemProxyState::default()), "");
        assert_eq!(
            format_proxy_server(&SystemProxyState {
                enable: false,
                host: String::new(),
                port: 0,
                bypass: String::new(),
                raw_server: Some(":0".into()),
                auto_config_url: None,
                auto_detect: false,
                connections: BTreeMap::new(),
            }),
            ""
        );
        assert_eq!(
            format_proxy_server(&SystemProxyState {
                enable: true,
                host: "::1".into(),
                port: 7897,
                ..Default::default()
            }),
            "[::1]:7897"
        );
        assert_eq!(
            format_proxy_server(&SystemProxyState {
                enable: true,
                host: "127.0.0.1".into(),
                port: 7890,
                raw_server: Some("http=127.0.0.1:7890;https=127.0.0.1:7890".into()),
                ..Default::default()
            }),
            "http=127.0.0.1:7890;https=127.0.0.1:7890"
        );
    }

    #[test]
    fn default_bypass_presets_and_merge_dedup() {
        let defaults = default_sysproxy_bypass();
        assert!(defaults.iter().any(|e| e == "localhost"));
        #[cfg(not(windows))]
        {
            assert!(defaults.iter().any(|e| e == "::1"));
            assert!(defaults.iter().any(|e| e == "100.64.0.0/10"));
            assert!(defaults.iter().any(|e| e == "169.254.0.0/16"));
            assert!(defaults.iter().any(|e| e == "*.lan"));
            assert!(defaults.iter().any(|e| e == "*.internal"));
            assert!(defaults.iter().any(|e| e == "*.home.arpa"));
            assert!(defaults.iter().any(|e| e == "*.localdomain"));
        }
        #[cfg(windows)]
        {
            assert!(
                !defaults.iter().any(|e| e == "::1"),
                "Windows WinINET rejects unbracketed IPv6 literal `::1` with ERROR_INVALID_PARAMETER (87)"
            );
            assert!(
                !defaults
                    .iter()
                    .any(|e| e.to_ascii_lowercase().contains("fe80")),
                "Windows default bypass must never include wildcard IPv6 [fe80::*]"
            );
            assert!(defaults.iter().any(|e| e == "<local>"));
            assert!(defaults.iter().any(|e| e == "[::1]"));
            assert!(defaults.iter().any(|e| e == "192.168.*"));
            assert!(defaults.iter().any(|e| e == "169.254.*"));
            assert!(defaults.iter().any(|e| e == "*.local"));
            assert!(defaults.iter().any(|e| e == "*.lan"));
            assert!(defaults.iter().any(|e| e == "*.internal"));
            assert!(defaults.iter().any(|e| e == "*.home.arpa"));
            assert!(defaults.iter().any(|e| e == "*.localdomain"));
            assert!(defaults.iter().any(|e| e == "172.16.*"));
            assert!(defaults.iter().any(|e| e == "172.31.*"));
            assert!(defaults.iter().any(|e| e == "100.64.*"));
            assert!(defaults.iter().any(|e| e == "100.127.*"));
        }

        let merged = effective_sysproxy_bypass(
            &[
                " LOCALHOST ".into(),
                "corp.internal".into(),
                "".into(),
                "CORP.INTERNAL".into(),
                "::1".into(),
            ],
            true,
        );
        assert_eq!(
            merged
                .iter()
                .filter(|e| e.eq_ignore_ascii_case("localhost"))
                .count(),
            1
        );
        assert_eq!(
            merged
                .iter()
                .filter(|e| e.eq_ignore_ascii_case("corp.internal"))
                .count(),
            1
        );
        #[cfg(windows)]
        {
            assert!(!merged.iter().any(|e| e == "::1"));
            assert_eq!(merged.iter().filter(|e| e.as_str() == "[::1]").count(), 1);
        }

        let custom_only = effective_sysproxy_bypass(&["custom.lan".into()], false);
        assert_eq!(custom_only, vec!["custom.lan"]);
    }

    fn win(token: &str) -> Option<Vec<String>> {
        normalize_windows_bypass_entry(token)
    }

    fn one(entry: &str) -> Option<Vec<String>> {
        Some(vec![entry.to_owned()])
    }

    #[test]
    fn windows_bypass_normalization_keeps_wininet_accepted_forms() {
        for accepted in [
            "localhost",
            "127.*",
            "*.local",
            "<local>",
            "<-loopback>",
            "[::1]",
            "[fe80::*]",
            "[::1]:8080",
            "127.0.0.1:8080",
            "*.local:443",
            "http://localhost:8080",
            "https://*.example.com",
            "http://[::1]:8080",
            "foo_bar.lan",
        ] {
            assert_eq!(win(accepted), one(accepted), "{accepted}");
        }
        assert_eq!(win("  localhost  "), one("localhost"));
    }

    #[test]
    fn windows_bypass_normalization_brackets_bare_ipv6_entries() {
        assert_eq!(win("::1"), one("[::1]"));
        assert_eq!(win("fe80::1"), one("[fe80::1]"));
        assert_eq!(win("fe80::*"), one("[fe80::*]"));
        assert_eq!(win("http://::1"), one("http://[::1]"));
    }

    #[test]
    fn windows_bypass_normalization_expands_ipv4_cidr_to_exact_wildcards() {
        assert_eq!(win("10.0.0.0/8"), one("10.*"));
        assert_eq!(win("192.168.0.0/16"), one("192.168.*"));
        assert_eq!(win("192.168.1.0/24"), one("192.168.1.*"));
        assert_eq!(win("192.168.1.7/32"), one("192.168.1.7"));
        // Host bits are masked off before expansion.
        assert_eq!(win("10.1.2.3/8"), one("10.*"));

        let private = win("172.16.0.0/12").unwrap();
        assert_eq!(private.len(), 16);
        assert_eq!(private.first().map(String::as_str), Some("172.16.*"));
        assert_eq!(private.last().map(String::as_str), Some("172.31.*"));

        let cgnat = win("100.64.0.0/10").unwrap();
        assert_eq!(cgnat.len(), 64);
        assert_eq!(cgnat.first().map(String::as_str), Some("100.64.*"));
        assert_eq!(cgnat.last().map(String::as_str), Some("100.127.*"));

        let hosts = win("192.168.1.192/26").unwrap();
        assert_eq!(hosts.len(), 64);
        assert_eq!(hosts.first().map(String::as_str), Some("192.168.1.192"));
        assert_eq!(hosts.last().map(String::as_str), Some("192.168.1.255"));
    }

    #[test]
    fn windows_bypass_normalization_drops_inexpressible_tokens() {
        for rejected in [
            "fe80::/10",
            "fc00::/7",
            "*:*",
            "foo:*",
            "localhost:99999",
            "0.0.0.0/0",
            "10.0.0.0/9",
            "192.168.1.128/25",
            "10.0.0.0/33",
            "300.1.1.1/8",
            "*.lan/16",
            "[::1",
            "[zz::1]",
            "[::1]:http",
            "://localhost",
            "ht tp://x",
            ":8080",
        ] {
            assert_eq!(win(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn windows_bypass_list_sanitization_reports_dropped_entries_and_places_local_last() {
        let resolved = sanitize_windows_bypass_list(
            "localhost; ::1; [::1]; fe80::1, <local>\n192.168.0.0/16 fe80::/10;*:*;;",
        );
        assert_eq!(
            resolved.entries,
            ["localhost", "[::1]", "[fe80::1]", "192.168.*", "<local>"]
        );
        assert_eq!(resolved.dropped, ["fe80::/10", "*:*"]);
    }

    #[test]
    fn windows_bypass_enforces_2000_char_ceiling_deterministically_and_preserves_local_at_end() {
        let mut items = vec!["localhost".to_owned(), "<local>".to_owned()];
        for idx in 0..200 {
            items.push(format!("service-{idx:03}.corp.internal.example.com"));
        }
        let raw = items.join(";");
        let resolved = sanitize_windows_bypass_list(&raw);
        let joined = resolved.entries.join(";");
        assert!(
            joined.encode_utf16().count() <= WINDOWS_MAX_BYPASS_CHARS,
            "joined bypass exceeded WinINET ceiling: {} chars",
            joined.encode_utf16().count()
        );
        assert_eq!(
            resolved.entries.first().map(String::as_str),
            Some("localhost")
        );
        assert_eq!(resolved.entries.last().map(String::as_str), Some("<local>"));
        assert!(
            !resolved.dropped.is_empty(),
            "overflow entries must be recorded in dropped for warning display"
        );
        // Re-running sanitization on the already-truncated string is idempotent (no drift).
        let reparsed = sanitize_windows_bypass_list(&joined);
        assert_eq!(reparsed.entries, resolved.entries);
        assert!(reparsed.dropped.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_default_bypass_exact_utf16_budget_and_two_tier_custom_protection() {
        let core = default_sysproxy_bypass_core();
        let extended = default_sysproxy_bypass_extended();
        let defaults = default_sysproxy_bypass();

        assert_eq!(core.join(";").encode_utf16().count(), 249);
        assert_eq!(extended.len(), 64);
        assert_eq!(extended.first().map(String::as_str), Some("100.64.*"));
        assert_eq!(extended.last().map(String::as_str), Some("100.127.*"));
        assert_eq!(defaults.join(";").encode_utf16().count(), 853);
        assert_eq!(defaults.last().map(String::as_str), Some("<local>"));
        assert!(
            !defaults
                .iter()
                .any(|e| e.to_ascii_lowercase().contains("fe80"))
        );

        let default_resolved = resolve_sysproxy_bypass(&[], true);
        assert!(!default_resolved.extended_defaults_omitted);
        assert!(default_resolved.dropped.is_empty());
        assert_eq!(default_resolved.entries, defaults);

        // ~1500 UTF-16 code units of custom enterprise domains (52 entries * 28 chars + 51 seps = 1507).
        let custom_1500: Vec<String> = (0..52)
            .map(|idx| format!("svc-{idx:02}.corp-intranet.example"))
            .collect();
        let custom_1500_len = custom_1500.join(";").encode_utf16().count();
        assert!(
            (1500..=1550).contains(&custom_1500_len),
            "{custom_1500_len}"
        );

        let resolved_1500 = resolve_sysproxy_bypass(&custom_1500, true);
        let joined_1500 = resolved_1500.entries.join(";");
        assert!(joined_1500.encode_utf16().count() <= WINDOWS_MAX_BYPASS_CHARS);
        assert_eq!(
            resolved_1500.entries.last().map(String::as_str),
            Some("<local>")
        );
        // Every single custom entry is preserved; only extended 100.64.0.0/10 yields as a whole.
        for custom_entry in &custom_1500 {
            assert!(
                resolved_1500.entries.contains(custom_entry),
                "custom entry `{custom_entry}` must not be truncated by extended defaults"
            );
        }
        assert!(
            !resolved_1500.entries.iter().any(|e| e.starts_with("100.")),
            "extended defaults must yield as a whole when remaining space is insufficient"
        );
        assert!(resolved_1500.extended_defaults_omitted);
        assert_eq!(resolved_1500.dropped, vec!["100.64.0.0/10".to_owned()]);
        // Idempotent across WinINET drift checks.
        let reparsed_1500 = sanitize_windows_bypass_list(&joined_1500);
        assert_eq!(reparsed_1500.entries, resolved_1500.entries);
        assert!(reparsed_1500.dropped.is_empty());

        // ~2100 UTF-16 code units of custom domains (73 entries * 28 chars + 72 seps = 2116).
        let custom_2100: Vec<String> = (0..73)
            .map(|idx| format!("svc-{idx:02}.corp-intranet.example"))
            .collect();
        let custom_2100_len = custom_2100.join(";").encode_utf16().count();
        assert!(custom_2100_len >= 2100, "{custom_2100_len}");

        let resolved_2100_with_defaults = resolve_sysproxy_bypass(&custom_2100, true);
        assert!(
            resolved_2100_with_defaults
                .entries
                .join(";")
                .encode_utf16()
                .count()
                <= WINDOWS_MAX_BYPASS_CHARS
        );
        assert_eq!(
            resolved_2100_with_defaults
                .entries
                .last()
                .map(String::as_str),
            Some("<local>")
        );
        assert!(resolved_2100_with_defaults.extended_defaults_omitted);
        assert!(
            resolved_2100_with_defaults
                .dropped
                .iter()
                .any(|e| e == "100.64.0.0/10")
        );
        assert!(
            resolved_2100_with_defaults
                .dropped
                .iter()
                .any(|e| e.starts_with("svc-")),
            "overflow custom entries must be reported in dropped"
        );

        let resolved_2100_custom_only = resolve_sysproxy_bypass(&custom_2100, false);
        assert!(
            resolved_2100_custom_only
                .entries
                .join(";")
                .encode_utf16()
                .count()
                <= WINDOWS_MAX_BYPASS_CHARS
        );
        assert!(!resolved_2100_custom_only.extended_defaults_omitted);
        assert!(
            resolved_2100_custom_only
                .dropped
                .iter()
                .any(|e| e.starts_with("svc-"))
        );
    }

    #[test]
    fn per_connection_ras_state_detects_new_vpn_drift_and_restores_independently() {
        let tmp = TempDir::new().unwrap();
        let mut connections = BTreeMap::new();
        connections.insert(
            "CorpVPN".into(),
            SystemProxyConnectionState {
                enable: false,
                host: String::new(),
                port: 0,
                bypass: "*.corp".into(),
                raw_server: None,
                auto_config_url: Some("http://vpn.corp/auto.pac".into()),
                auto_detect: false,
            },
        );
        let original = SystemProxyState {
            enable: false,
            host: String::new(),
            port: 0,
            bypass: String::new(),
            raw_server: None,
            auto_config_url: None,
            auto_detect: true,
            connections,
        };
        let backend = InMemorySystemProxyBackend::new_detailed(original.clone());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        let bypass = vec!["localhost".into(), "<local>".into()];

        manager.enable("127.0.0.1", 7897, &bypass).unwrap();
        assert!(!manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());

        // Simulate a newly connected VPN RAS entry without Verve's proxy.
        let mut with_new_vpn = backend.detailed_snapshot();
        with_new_vpn.connections.insert(
            "NewVPN".into(),
            SystemProxyConnectionState {
                enable: false,
                ..Default::default()
            },
        );
        backend.apply_detailed(&with_new_vpn).unwrap();
        assert!(
            manager.check_drift("127.0.0.1", 7897, &bypass).unwrap(),
            "newly connected RAS/VPN entry missing takeover must trigger drift"
        );

        // Restore LAN and CorpVPN while preserving the newly added connection.
        manager.disable().unwrap();
        let mut expected = original;
        expected
            .connections
            .insert("NewVPN".into(), SystemProxyConnectionState::default());
        assert_eq!(backend.detailed_snapshot(), expected);
    }

    #[test]
    fn default_bypass_presets_survive_platform_normalization_unchanged() {
        let defaults = default_sysproxy_bypass();
        let resolved = resolve_sysproxy_bypass(&[], true);
        assert!(resolved.dropped.is_empty(), "{:?}", resolved.dropped);
        assert_eq!(resolved.entries, defaults);
    }

    #[test]
    fn resolve_bypass_splits_custom_lists_and_reports_dropped_entries() {
        let custom = vec![
            "corp.internal;LOCALHOST".to_owned(),
            "10.0.0.0/8, fe80::/10".to_owned(),
        ];
        let resolved = resolve_sysproxy_bypass(&custom, false);
        if cfg!(windows) {
            assert_eq!(resolved.entries, ["corp.internal", "LOCALHOST", "10.*"]);
            assert_eq!(resolved.dropped, ["fe80::/10"]);
        } else {
            assert_eq!(
                resolved.entries,
                ["corp.internal", "LOCALHOST", "10.0.0.0/8", "fe80::/10"]
            );
            assert!(resolved.dropped.is_empty());
        }
        assert_eq!(effective_sysproxy_bypass(&custom, false), resolved.entries);
    }

    #[cfg(windows)]
    #[test]
    fn windows_enable_with_cidr_bypass_applies_wildcards_without_drift() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::default();
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        let bypass = vec![
            "localhost".into(),
            "192.168.0.0/16".into(),
            "fe80::/10".into(),
        ];

        manager.enable("127.0.0.1", 7897, &bypass).unwrap();
        assert_eq!(backend.snapshot().bypass, "localhost;192.168.*");
        assert!(!manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_drift_check_treats_bare_and_bracketed_ipv6_equivalently() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::default();
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        let bypass = vec!["localhost".into(), "::1".into(), "<local>".into()];

        manager.enable("127.0.0.1", 7897, &bypass).unwrap();
        assert_eq!(backend.snapshot().bypass, "localhost;[::1];<local>");
        assert!(!manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());
    }

    #[test]
    fn bypass_normalization_and_drift_detection_catch_bypass_and_pac_tampering() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::new_detailed(SystemProxyState {
            enable: false,
            host: String::new(),
            port: 0,
            bypass: String::new(),
            raw_server: None,
            auto_config_url: Some("http://corp.local/proxy.pac".into()),
            auto_detect: true,
            connections: BTreeMap::new(),
        });
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        let bypass = vec!["localhost".into(), "127.*".into(), "<local>".into()];

        // Enable clears PAC & AutoDetect while preserving original in marker.
        manager.enable("127.0.0.1", 7897, &bypass).unwrap();
        let active = backend.detailed_snapshot();
        assert!(active.enable);
        assert!(!active.has_active_pac());
        assert!(!active.auto_detect);
        assert!(!manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());

        // Bypass-list drift (even with identical host/port) is detected!
        backend
            .apply_detailed(&SystemProxyState {
                enable: true,
                host: "127.0.0.1".into(),
                port: 7897,
                bypass: "localhost".into(),
                raw_server: None,
                auto_config_url: None,
                auto_detect: false,
                connections: BTreeMap::new(),
            })
            .unwrap();
        assert!(manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());
        assert!(manager.ensure_takeover("127.0.0.1", 7897, &bypass).unwrap());
        assert!(!manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());

        // External PAC injection is also detected as drift!
        backend
            .apply_detailed(&SystemProxyState {
                enable: true,
                host: "127.0.0.1".into(),
                port: 7897,
                bypass: join_bypass_list(&bypass),
                raw_server: None,
                auto_config_url: Some("http://evil.local/pac".into()),
                auto_detect: false,
                connections: BTreeMap::new(),
            })
            .unwrap();
        assert!(manager.check_drift("127.0.0.1", 7897, &bypass).unwrap());
        assert!(manager.ensure_takeover("127.0.0.1", 7897, &bypass).unwrap());

        // Disable restores original PAC & AutoDetect cleanly!
        manager.disable().unwrap();
        let restored = backend.detailed_snapshot();
        assert!(!restored.enable);
        assert_eq!(
            restored.auto_config_url.as_deref(),
            Some("http://corp.local/proxy.pac")
        );
        assert!(restored.auto_detect);
        assert_eq!(format_proxy_server(&restored), "");
    }

    #[test]
    fn corrupted_crash_marker_recovers_gracefully_across_enable_disable_and_heal() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::new(SystemProxySnapshot::default());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        // Corrupted marker during heal_if_crashed().
        std::fs::write(manager.marker_path(), b"{not-valid-json").unwrap();
        assert!(manager.heal_if_crashed().unwrap());
        assert!(!manager.marker_path().exists());

        // Corrupted marker during disable().
        std::fs::write(manager.marker_path(), b"<<<corrupt>>>").unwrap();
        manager.disable().unwrap();
        assert!(!manager.marker_path().exists());

        // Corrupted marker during enable().
        std::fs::write(manager.marker_path(), b"broken").unwrap();
        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .unwrap();
        assert!(manager.marker_path().exists());
        assert!(backend.snapshot().enable);
    }

    #[test]
    fn enable_writes_marker_before_apply_and_disable_restores_original() {
        let tmp = TempDir::new().unwrap();
        let initial = SystemProxySnapshot {
            enable: false,
            host: "192.168.1.10".into(),
            port: 8888,
            bypass: "localhost".into(),
        };
        let backend = InMemorySystemProxyBackend::new(initial.clone());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        assert!(!manager.marker_path().exists());

        let bypass = vec!["127.0.0.1".into(), "localhost".into()];
        manager
            .enable("127.0.0.1", 7890, &bypass)
            .expect("enable should succeed");

        assert!(manager.marker_path().exists());
        let current = backend.snapshot();
        assert!(current.enable);
        assert_eq!(current.host, "127.0.0.1");
        assert_eq!(current.port, 7890);

        manager.disable().expect("disable should succeed");
        assert!(!manager.marker_path().exists());
        assert_eq!(backend.snapshot(), initial);

        manager
            .disable()
            .expect("idempotent disable should succeed");
    }

    #[test]
    fn heal_if_crashed_restores_proxy_when_takeover_still_active() {
        let tmp = TempDir::new().unwrap();
        let original = SystemProxySnapshot {
            enable: true,
            host: "corp-proxy.internal".into(),
            port: 3128,
            bypass: "*.internal".into(),
        };
        let backend = InMemorySystemProxyBackend::new(original.clone());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        assert!(!manager.heal_if_crashed().unwrap());

        manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .unwrap();
        assert!(manager.marker_path().exists());

        let restarted = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        assert!(restarted.heal_if_crashed().unwrap());
        assert!(!restarted.marker_path().exists());
        assert_eq!(backend.snapshot(), original);
    }

    #[test]
    fn disable_preserves_newer_foreign_proxy_and_only_drops_marker() {
        let tmp = TempDir::new().unwrap();
        let backend = InMemorySystemProxyBackend::new_detailed(corp_original());
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        manager.enable("127.0.0.1", 7897, &[]).unwrap();
        let foreign = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 10809,
            ..Default::default()
        };
        backend.apply_detailed(&foreign).unwrap();

        manager.disable().unwrap();
        assert!(!manager.marker_path().exists());
        assert_eq!(
            backend.detailed_snapshot(),
            foreign,
            "another application's newer proxy must not be overwritten by the stale original"
        );
    }

    #[test]
    fn heal_if_crashed_preserves_user_modified_proxy_and_clears_stale_marker() {
        let tmp = TempDir::new().unwrap();
        let original = SystemProxySnapshot::default();
        let backend = InMemorySystemProxyBackend::new(original);
        let manager = SystemProxyManager::with_backend(tmp.path(), backend.clone());

        manager.enable("127.0.0.1", 7897, &[]).unwrap();

        let manual = SystemProxySnapshot {
            enable: true,
            host: "10.0.0.2".into(),
            port: 9000,
            bypass: String::new(),
        };
        backend.apply(&manual).unwrap();

        let restarted = SystemProxyManager::with_backend(tmp.path(), backend.clone());
        assert!(restarted.heal_if_crashed().unwrap());
        assert!(!restarted.marker_path().exists());
        assert_eq!(backend.snapshot(), manual);
    }

    #[test]
    fn drift_reason_reports_specific_lan_and_ras_drift_causes() {
        let bypass = vec!["localhost".to_owned()];
        let mut state = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7897,
            bypass: "localhost".into(),
            ..Default::default()
        };
        assert_eq!(state.drift_reason("127.0.0.1", 7897, &bypass), None);

        state.auto_detect = true;
        assert_eq!(
            state.drift_reason("127.0.0.1", 7897, &bypass).as_deref(),
            Some("lan:auto_detect")
        );
        state.auto_detect = false;

        state.connections.insert(
            "CorpVPN".into(),
            SystemProxyConnectionState {
                enable: false,
                host: String::new(),
                port: 0,
                bypass: String::new(),
                raw_server: None,
                auto_config_url: None,
                auto_detect: false,
            },
        );
        assert_eq!(
            state.drift_reason("127.0.0.1", 7897, &bypass).as_deref(),
            Some("ras(CorpVPN):disabled")
        );
    }
}
