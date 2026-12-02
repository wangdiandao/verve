//! System proxy takeover, OS-aware default bypass presets, atomic snapshot persistence,
//! drift detection, and resilient crash self-healing.

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::SysError;

/// File name of the atomic takeover marker stored inside the runtime directory.
const TAKEOVER_MARKER_FILE: &str = "sysproxy_takeover.json";

/// Returns the battle-tested default OS system proxy bypass list for the current platform.
///
/// - **Windows**: WinINET wildcard list (`localhost`, `127.*`, `[::1]`, `10.*`,
///   `172.16.*`–`172.31.*`, `192.168.*`, `169.254.*`, `*.local`, `<local>`).
/// - **macOS**: CIDR + local domain list (`127.0.0.1`, `192.168.0.0/16`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `100.64.0.0/10`, `localhost`, `*.local`, `::1`, `<local>`).
/// - **Linux**: CIDR + local domain list (`localhost`, `127.0.0.1`, `10.0.0.0/8`,
///   `172.16.0.0/12`, `192.168.0.0/16`, `::1`, `*.local`).
pub fn default_sysproxy_bypass() -> Vec<String> {
    crate::platform::default_sysproxy_bypass()
}

/// Normalizes a single proxy bypass entry for Windows WinINET compatibility.
///
/// WinINET `InternetSetOptionW(INTERNET_OPTION_PER_CONNECTION_OPTION)` treats `:` as a
/// `host:port` delimiter and rejects unbracketed IPv6 literals or wildcards (such as `::1`,
/// `fe80::1`, `fe80::*`, or `http://::1`) with `ERROR_INVALID_PARAMETER` (os error 87).
/// Wrapping bare IPv6 host tokens in square brackets preserves bypass semantics while satisfying
/// WinINET validation.
pub(crate) fn normalize_windows_bypass_entry(entry: &str) -> String {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let (scheme_prefix, host_part) = match trimmed.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, trimmed),
    };

    let is_bare_ipv6 = !host_part.starts_with('[')
        && !host_part.ends_with(']')
        && !host_part.contains('/')
        && host_part.matches(':').count() >= 2;

    if is_bare_ipv6 {
        match scheme_prefix {
            Some(scheme) => format!("{scheme}://[{host_part}]"),
            None => format!("[{host_part}]"),
        }
    } else {
        trimmed.to_owned()
    }
}

/// Splits, normalizes bare IPv6 entries for WinINET, deduplicates case-insensitively in order,
/// and rejoins a raw Windows bypass list with `;`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn sanitize_windows_bypass_list(raw: &str) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for entry in raw.split([';', ',', '\n', '\r']) {
        let normalized = normalize_windows_bypass_entry(entry);
        if !normalized.is_empty() && seen.insert(normalized.to_ascii_lowercase()) {
            out.push(normalized);
        }
    }

    out.join(";")
}

fn normalize_platform_bypass_entry(entry: &str) -> String {
    #[cfg(windows)]
    {
        normalize_windows_bypass_entry(entry)
    }
    #[cfg(not(windows))]
    {
        entry.trim().to_owned()
    }
}

/// Builds the effective system proxy bypass list by optionally merging
/// [`default_sysproxy_bypass`] with `custom` entries while trimming whitespace, applying
/// platform-required syntax normalization (such as bracketing bare IPv6 entries for Windows
/// WinINET), and deduplicating case-insensitively in order.
pub fn effective_sysproxy_bypass(custom: &[String], use_default_bypass: bool) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    if use_default_bypass {
        for entry in default_sysproxy_bypass() {
            let normalized = normalize_platform_bypass_entry(&entry);
            if !normalized.is_empty() && seen.insert(normalized.to_ascii_lowercase()) {
                out.push(normalized);
            }
        }
    }

    for entry in custom {
        let normalized = normalize_platform_bypass_entry(entry);
        if !normalized.is_empty() && seen.insert(normalized.to_ascii_lowercase()) {
            out.push(normalized);
        }
    }

    out
}

/// Joins `bypass` entries using the current platform's separator (`;` on Windows, `,` on Unix),
/// applying platform-required entry normalization and deduplicating case-insensitively in order.
pub fn join_bypass_list(bypass: &[String]) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for entry in bypass {
        let normalized = normalize_platform_bypass_entry(entry);
        if !normalized.is_empty() && seen.insert(normalized.to_ascii_lowercase()) {
            out.push(normalized);
        }
    }

    out.join(crate::platform::SYSPROXY_BYPASS_SEPARATOR)
}

/// Splits and normalizes a raw OS bypass string into a sorted, deduplicated lowercase list
/// suitable for drift comparison across separator/casing variations.
pub fn normalize_bypass_entries(raw: &str) -> Vec<String> {
    let set: BTreeSet<String> = raw
        .split([';', ',', '\n', '\r'])
        .map(normalize_platform_bypass_entry)
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.to_ascii_lowercase())
        .collect();
    set.into_iter().collect()
}

fn normalize_bypass_slice(entries: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = entries
        .iter()
        .flat_map(|item| item.split([';', ',', '\n', '\r']))
        .map(normalize_platform_bypass_entry)
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.to_ascii_lowercase())
        .collect();
    set.into_iter().collect()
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

/// Extended OS system proxy state preserving Windows PAC (`AutoConfigURL`), `AutoDetect`,
/// and non-canonical `ProxyServer` formats (such as per-protocol `http=...;https=...`).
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

    /// Returns `true` when this OS proxy state matches Verve's manual proxy takeover
    /// (manual proxy enabled on `host:port`, matching normalized bypass list, no conflicting PAC
    /// or AutoDetect, and no per-protocol raw override).
    pub fn matches_takeover(&self, host: &str, port: u16, bypass: &[String]) -> bool {
        self.enable
            && !self.has_active_pac()
            && !self.auto_detect
            && self.raw_server.is_none()
            && normalize_host_for_compare(&self.host) == normalize_host_for_compare(host)
            && self.port == port
            && normalize_bypass_entries(&self.bypass) == normalize_bypass_slice(bypass)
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
}

impl TakeoverMarker {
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
        #[cfg(not(windows))]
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
        #[cfg(not(windows))]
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
        #[cfg(not(windows))]
        {
            Ok(SystemProxyState::from_snapshot(self.get_current()?))
        }
    }

    fn apply_detailed(&self, state: &SystemProxyState) -> Result<(), SysError> {
        #[cfg(windows)]
        {
            crate::platform::sysproxy::apply_detailed(state)
        }
        #[cfg(not(windows))]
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
    /// Reads the current system proxy (including PAC / AutoDetect / raw server on Windows) and
    /// atomically writes the takeover marker file *before* applying the new proxy configuration.
    /// If `backend.apply_detailed()` fails, any newly created marker is cleaned up (or the
    /// previous marker is restored) so no stale marker remains on disk. Corrupted marker JSON is
    /// recovered gracefully instead of permanently blocking future enable/disable operations.
    pub fn enable(&self, host: &str, port: u16, bypass: &[String]) -> Result<(), SysError> {
        let bypass_joined = join_bypass_list(bypass);
        let previous_marker = self.read_marker_lenient()?;
        let marker = match previous_marker.as_ref() {
            Some(existing) => TakeoverMarker {
                original: existing.original.clone(),
                takeover_host: host.to_owned(),
                takeover_port: port,
                original_detailed: existing.original_detailed.clone(),
                takeover_bypass: Some(bypass_joined.clone()),
            },
            None => {
                let current = self.backend.get_detailed()?;
                TakeoverMarker {
                    original: current.to_snapshot(),
                    takeover_host: host.to_owned(),
                    takeover_port: port,
                    original_detailed: Some(current),
                    takeover_bypass: Some(bypass_joined.clone()),
                }
            }
        };

        self.write_marker_atomic(&marker)?;

        let desired = SystemProxyState {
            enable: true,
            host: host.to_owned(),
            port,
            bypass: bypass_joined,
            raw_server: None,
            auto_config_url: None,
            auto_detect: false,
        };
        if let Err(err) = self.backend.apply_detailed(&desired) {
            match previous_marker.as_ref() {
                Some(prev) => {
                    let _ = self.write_marker_atomic(prev);
                }
                None => {
                    let _ = remove_file_if_exists(&self.marker_path);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    /// Checks whether the live OS system proxy has drifted from Verve's desired takeover target
    /// (`enable`, `host`, `port`, normalized `bypass`, and absence of conflicting PAC/AutoDetect).
    ///
    /// Returns `Ok(true)` if drift is detected, or `Ok(false)` when the OS proxy matches.
    pub fn check_drift(&self, host: &str, port: u16, bypass: &[String]) -> Result<bool, SysError> {
        let current = self.backend.get_detailed()?;
        Ok(!current.matches_takeover(host, port, bypass))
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
    /// If the crash marker JSON on disk is corrupted, removes the corrupted marker and
    /// succeeds cleanly instead of permanently bricking system proxy control.
    pub fn disable(&self) -> Result<(), SysError> {
        let Some(marker) = self.read_marker_lenient()? else {
            return Ok(());
        };

        let original = marker.original_state();
        self.backend.apply_detailed(&original)?;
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

        let current = self.backend.get_detailed()?;
        if current.enable
            && normalize_host_for_compare(&current.host)
                == normalize_host_for_compare(&marker.takeover_host)
            && current.port == marker.takeover_port
        {
            let original = marker.original_state();
            self.backend.apply_detailed(&original)?;
        }

        remove_file_if_exists(&self.marker_path)?;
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

    struct FailingApplyBackend {
        current: SystemProxySnapshot,
    }

    impl SystemProxyBackend for FailingApplyBackend {
        fn get_current(&self) -> Result<SystemProxySnapshot, SysError> {
            Ok(self.current.clone())
        }

        fn apply(&self, _snapshot: &SystemProxySnapshot) -> Result<(), SysError> {
            Err(SysError::Proxy("simulated OS apply failure".into()))
        }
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
        assert!(defaults.iter().any(|e| e == "::1"));
        #[cfg(windows)]
        {
            assert!(
                !defaults.iter().any(|e| e == "::1"),
                "Windows WinINET rejects unbracketed IPv6 literal `::1` with ERROR_INVALID_PARAMETER (87)"
            );
            assert!(defaults.iter().any(|e| e == "<local>"));
            assert!(defaults.iter().any(|e| e == "[::1]"));
            assert!(defaults.iter().any(|e| e == "192.168.*"));
            assert!(defaults.iter().any(|e| e == "169.254.*"));
            assert!(defaults.iter().any(|e| e == "*.local"));
            assert!(defaults.iter().any(|e| e == "172.16.*"));
            assert!(defaults.iter().any(|e| e == "172.31.*"));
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

    #[test]
    fn windows_bypass_normalization_brackets_bare_ipv6_entries() {
        assert_eq!(normalize_windows_bypass_entry("::1"), "[::1]");
        assert_eq!(normalize_windows_bypass_entry("  fe80::1  "), "[fe80::1]");
        assert_eq!(normalize_windows_bypass_entry("fe80::*"), "[fe80::*]");
        assert_eq!(normalize_windows_bypass_entry("http://::1"), "http://[::1]");
        assert_eq!(normalize_windows_bypass_entry("[::1]"), "[::1]");
        assert_eq!(normalize_windows_bypass_entry("[::1]:8080"), "[::1]:8080");
        assert_eq!(
            normalize_windows_bypass_entry("http://[::1]:8080"),
            "http://[::1]:8080"
        );
        assert_eq!(
            normalize_windows_bypass_entry("127.0.0.1:8080"),
            "127.0.0.1:8080"
        );
        assert_eq!(
            normalize_windows_bypass_entry("http://localhost:8080"),
            "http://localhost:8080"
        );
        assert_eq!(normalize_windows_bypass_entry("localhost"), "localhost");
        assert_eq!(normalize_windows_bypass_entry("127.*"), "127.*");
        assert_eq!(normalize_windows_bypass_entry("*.local"), "*.local");
        assert_eq!(normalize_windows_bypass_entry("<local>"), "<local>");
        assert_eq!(normalize_windows_bypass_entry("fc00::/7"), "fc00::/7");

        assert_eq!(
            sanitize_windows_bypass_list("localhost; ::1; [::1]; fe80::1, <local>"),
            "localhost;[::1];[fe80::1];<local>"
        );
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
    fn enable_cleans_up_marker_when_backend_apply_fails() {
        let tmp = TempDir::new().unwrap();
        let backend = FailingApplyBackend {
            current: SystemProxySnapshot::default(),
        };
        let manager = SystemProxyManager::with_backend(tmp.path(), backend);

        let err = manager
            .enable("127.0.0.1", 7897, &["localhost".into()])
            .expect_err("failing apply must propagate error");
        assert!(matches!(err, SysError::Proxy(_)));
        assert!(
            !manager.marker_path().exists(),
            "stale crash marker must be removed when apply() fails"
        );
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
}
