//! First-start geo database bootstrap (GeoIP / GeoSite / ASN) for the Mihomo working directory.
//!
//! Mihomo loads `Country.mmdb`, `GeoSite.dat`, `GeoIP.dat`, or `ASN.mmdb` while parsing a config
//! that uses `GEOIP` / `GEOSITE` / `IP-ASN` rules or DNS geo filters, and downloads a missing
//! database itself from GitHub inside `mihomo -t` and at startup. On networks where GitHub is slow
//! or blocked that stalls (or fails) the very first start.
//!
//! Release builds bundle verified default databases in `geodata/` next to the application
//! executable, and Verve seeds any missing files from there into the runtime directory first
//! (never overwriting existing files) so completely offline first starts succeed immediately.
//! When any required database is still missing (for example in a dev build without bundled
//! geodata), Verve downloads it from the `MetaCubeX/meta-rules-dat` release with a jsDelivr
//! mirror fallback, verifies it against the published `.sha256sum`, and writes it atomically.
//! Later refreshes are left to the kernel's own geo update.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;
use sha2::{Digest, Sha256};
use verve_config::atomic_write_bytes;

use crate::direct_bypass::DirectBypass;
use crate::error::CoreError;
use crate::http::{
    OutboundRoute, build_outbound_routes, format_reqwest_error, is_loopback_url, send_get_on_route,
};
use crate::subscription::ProxyCredentials;

/// Subdirectory next to the application executable holding bundled default geo databases.
pub const BUNDLED_GEO_DATA_DIR_NAME: &str = "geodata";

/// Default download sources tried in order: the GitHub release, then the jsDelivr mirror.
pub const DEFAULT_GEO_DATA_SOURCES: [&str; 2] = [
    "https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest",
    "https://cdn.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release",
];

/// Hard upper bound for a single downloaded geo database (the largest, `GeoIP.dat`, is ~20 MiB).
pub const MAX_GEO_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Upper bound for a `.sha256sum` checksum file.
const MAX_SUM_BYTES: u64 = 1024;
/// Connect timeout for each geo request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Total timeout for downloading a checksum file.
const SUM_TIMEOUT: Duration = Duration::from_secs(30);
/// Total timeout for downloading one database from one source.
const FILE_TIMEOUT: Duration = Duration::from_secs(300);
/// Minimum number of received bytes between two progress notifications.
const PROGRESS_STEP_BYTES: u64 = 256 * 1024;
/// MaxMind DB metadata marker, located within the last 128 KiB of a valid `.mmdb` file.
const MMDB_MARKER: &[u8] = b"\xAB\xCD\xEFMaxMind.com";
const MMDB_METADATA_MAX: usize = 128 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GeoFormat {
    /// MaxMind DB (including MetaDB).
    Mmdb,
    /// v2ray `GeoIPList` / `GeoSiteList` protobuf.
    Dat,
}

/// A geo database Mihomo may load from its working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeoFile {
    /// File name inside the kernel working directory (Mihomo's default lookup name).
    pub name: &'static str,
    /// Asset name in the `meta-rules-dat` release (the same data Mihomo's default `geox-url`
    /// downloads).
    pub upstream: &'static str,
    format: GeoFormat,
}

/// `Country.mmdb` (GEOIP rules and DNS `fallback-filter.geoip` when `geodata-mode` is off).
pub const GEO_COUNTRY_MMDB: GeoFile = GeoFile {
    name: "Country.mmdb",
    upstream: "geoip.metadb",
    format: GeoFormat::Mmdb,
};
/// `ASN.mmdb` (`IP-ASN` / `SRC-IP-ASN` rules).
pub const GEO_ASN_MMDB: GeoFile = GeoFile {
    name: "ASN.mmdb",
    upstream: "GeoLite2-ASN.mmdb",
    format: GeoFormat::Mmdb,
};
/// `GeoIP.dat` (GEOIP rules when `geodata-mode: true`).
pub const GEO_GEOIP_DAT: GeoFile = GeoFile {
    name: "GeoIP.dat",
    upstream: "geoip.dat",
    format: GeoFormat::Dat,
};
/// `GeoSite.dat` (GEOSITE rules and `geosite:` DNS policies/filters).
pub const GEO_GEOSITE_DAT: GeoFile = GeoFile {
    name: "GeoSite.dat",
    upstream: "geosite.dat",
    format: GeoFormat::Dat,
};

/// Every geo database Verve knows about, in canonical order.
pub const ALL_GEO_FILES: [GeoFile; 4] = [
    GEO_COUNTRY_MMDB,
    GEO_GEOIP_DAT,
    GEO_GEOSITE_DAT,
    GEO_ASN_MMDB,
];

/// Returns `<exe_dir>/geodata` when the current executable path can be resolved.
pub fn default_bundled_geo_data_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(BUNDLED_GEO_DATA_DIR_NAME)))
}

/// Progress of the first-start geo database bootstrap published in
/// [`crate::RuntimeSlice::geo_data`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GeoDataState {
    /// No download is running and the last one (if any) succeeded.
    #[default]
    Idle,
    /// Downloading `file` (`index` of `count`, zero-based).
    Downloading {
        /// Working-directory file name being downloaded.
        file: String,
        /// Zero-based index of the current file.
        index: u32,
        /// Number of files being downloaded.
        count: u32,
        /// Bytes received for the current file.
        received_bytes: u64,
        /// Declared size of the current file, when the server sent one.
        total_bytes: Option<u64>,
    },
    /// Updates were downloaded and staged as `<name>.pending` because the live database file was
    /// locked by a running kernel (for example Windows `mmap`); they apply automatically before
    /// the next kernel start/restart.
    PendingRestart {
        /// Number of geo databases waiting to replace locked live files.
        pending_count: u32,
    },
    /// The last download failed; the kernel start was still attempted.
    Failed {
        /// Human-readable failure summary.
        message: String,
    },
}

/// Summary of a completed unified GeoData update batch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeoDataUpdateSummary {
    /// Number of geo files downloaded and written immediately.
    pub updated: usize,
    /// Number of geo files skipped because their local SHA-256 already matched upstream.
    pub skipped_up_to_date: usize,
    /// Number of geo files staged as `.pending` because the live file was locked by Mihomo.
    pub staged_pending: usize,
    /// `true` when at least one target file was fetched from a custom `geox-url`.
    pub used_custom_geox_url: bool,
}

/// Internal batch outcome preserving whether a custom `geox-url` failed so the coordinator can
/// optionally fall back to a running kernel's `POST /configs/geo`.
#[derive(Debug, Clone)]
pub(crate) struct GeoUpdateBatchOutcome {
    pub(crate) summary: GeoDataUpdateSummary,
    pub(crate) errors: Vec<String>,
    pub(crate) custom_geox_failed: bool,
}

/// Custom (non-default `meta-rules-dat`) `geox-url` overrides parsed from a compiled Mihomo YAML.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomGeoxUrls {
    /// Custom URL for `Country.mmdb` (`geox-url.mmdb`).
    pub mmdb: Option<String>,
    /// Custom URL for `GeoIP.dat` (`geox-url.geoip`).
    pub geoip: Option<String>,
    /// Custom URL for `GeoSite.dat` (`geox-url.geosite`).
    pub geosite: Option<String>,
    /// Custom URL for `ASN.mmdb` (`geox-url.asn`).
    pub asn: Option<String>,
}

impl CustomGeoxUrls {
    /// Returns `true` when no custom `geox-url` override was detected.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.mmdb.is_none() && self.geoip.is_none() && self.geosite.is_none() && self.asn.is_none()
    }

    /// Returns the custom URL configured for `file`, if any.
    #[must_use]
    pub fn custom_url_for(&self, file: &GeoFile) -> Option<&str> {
        match file.name {
            "Country.mmdb" => self.mmdb.as_deref(),
            "GeoIP.dat" => self.geoip.as_deref(),
            "GeoSite.dat" => self.geosite.as_deref(),
            "ASN.mmdb" => self.asn.as_deref(),
            _ => None,
        }
    }
}

/// Detects non-default `geox-url.{mmdb,geoip,geosite,asn}` entries in `compiled_yaml`.
///
/// URLs pointing at MetaCubeX's default `meta-rules-dat` GitHub or jsDelivr mirrors are treated
/// as default (returning `None`) so they use Verve's dual-source checksum-verified downloader.
#[must_use]
pub fn detect_custom_geox_urls(compiled_yaml: &str) -> CustomGeoxUrls {
    let Ok(root) = serde_yaml_ng::from_str::<Value>(compiled_yaml) else {
        return CustomGeoxUrls::default();
    };
    let Some(geox) = root.get("geox-url").and_then(Value::as_mapping) else {
        return CustomGeoxUrls::default();
    };
    let pick = |key: &str| -> Option<String> {
        let raw = geox.get(Value::String(key.to_owned()))?.as_str()?.trim();
        if raw.is_empty() || !(raw.starts_with("http://") || raw.starts_with("https://")) {
            return None;
        }
        if is_default_meta_rules_dat_url(raw) {
            return None;
        }
        Some(raw.to_owned())
    };
    CustomGeoxUrls {
        mmdb: pick("mmdb"),
        geoip: pick("geoip"),
        geosite: pick("geosite"),
        asn: pick("asn"),
    }
}

fn is_default_meta_rules_dat_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("github.com/metacubex/meta-rules-dat")
        || lower.contains("jsdelivr.net/gh/metacubex/meta-rules-dat")
}

/// Selects the target [`GeoFile`]s to refresh during a unified update: the union of databases
/// required by `compiled_yaml` (when present) and databases already existing in `runtime_dir`
/// (falling back to [`ALL_GEO_FILES`] when both are empty).
#[must_use]
pub fn select_geo_update_files(runtime_dir: &Path, compiled_yaml: Option<&str>) -> Vec<GeoFile> {
    let required = compiled_yaml.map(required_geo_files).unwrap_or_default();
    let selected: Vec<GeoFile> = ALL_GEO_FILES
        .iter()
        .copied()
        .filter(|file| required.contains(file) || geo_file_present(runtime_dir, file))
        .collect();
    if selected.is_empty() {
        ALL_GEO_FILES.to_vec()
    } else {
        selected
    }
}

/// Returns the staging path (`<dir>/<file.name>.pending`) used when a live geo file is locked.
#[must_use]
pub fn pending_geo_path(dir: &Path, file: &GeoFile) -> PathBuf {
    dir.join(format!("{}.pending", file.name))
}

/// Counts valid `.pending` geo database updates currently staged in `dir`.
#[must_use]
pub fn count_pending_geo_files(dir: &Path) -> usize {
    ALL_GEO_FILES
        .iter()
        .filter(|file| {
            std::fs::metadata(pending_geo_path(dir, file))
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        })
        .count()
}

/// Returns `true` when `err` indicates an OS file-locking conflict (such as a Windows `mmap`
/// sharing/lock violation while Mihomo holds a `.mmdb`/`.dat` open).
#[must_use]
pub fn is_file_locked_io_error(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33),
        // ERROR_USER_MAPPED_FILE (1224).
        if matches!(err.raw_os_error(), Some(5 | 32 | 33 | 1224)) {
            return true;
        }
    }
    false
}

/// Result of writing a verified geo database into the kernel runtime directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeoWriteOutcome {
    /// Atomically replaced the live database file.
    Written,
    /// Live database file was locked; staged to `<name>.pending` for application on next restart.
    StagedPending,
}

/// Writes `bytes` to `<dir>/<file.name>`, staging to `<dir>/<file.name>.pending` if an OS file
/// lock prevents replacing the live file.
pub fn write_geo_file_or_pending(
    dir: &Path,
    file: &GeoFile,
    bytes: &[u8],
) -> Result<GeoWriteOutcome, CoreError> {
    let target = dir.join(file.name);
    let pending = pending_geo_path(dir, file);
    match atomic_write_bytes(&target, bytes) {
        Ok(()) => {
            let _ = std::fs::remove_file(&pending);
            Ok(GeoWriteOutcome::Written)
        }
        Err(verve_config::ConfigError::Persist { source, .. })
            if is_file_locked_io_error(&source) =>
        {
            tracing::info!(
                file = file.name,
                error = %source,
                "live geo database is locked; staging update to .pending"
            );
            atomic_write_bytes(&pending, bytes)?;
            Ok(GeoWriteOutcome::StagedPending)
        }
        Err(err) => Err(err.into()),
    }
}

/// Applies any validated `<name>.pending` geo database updates staged in `dir` before starting or
/// restarting the kernel. Returns the number of files successfully applied.
pub fn apply_pending_geo_updates(dir: &Path) -> usize {
    let mut applied = 0;
    for file in &ALL_GEO_FILES {
        let pending = pending_geo_path(dir, file);
        let Ok(meta) = std::fs::metadata(&pending) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GEO_FILE_BYTES {
            tracing::warn!(
                file = file.name,
                path = %pending.display(),
                "discarding out-of-bounds pending geo database"
            );
            let _ = std::fs::remove_file(&pending);
            continue;
        }
        let Ok(data) = std::fs::read(&pending) else {
            continue;
        };
        if let Err(err) = check_format(file, &data) {
            tracing::warn!(
                file = file.name,
                error = %err,
                "discarding corrupt pending geo database"
            );
            let _ = std::fs::remove_file(&pending);
            continue;
        }
        let target = dir.join(file.name);
        match atomic_write_bytes(&target, &data) {
            Ok(()) => {
                let _ = std::fs::remove_file(&pending);
                tracing::info!(
                    file = file.name,
                    "applied staged .pending geo database update"
                );
                applied += 1;
            }
            Err(err) => {
                tracing::warn!(
                    file = file.name,
                    error = %err,
                    "failed to apply staged .pending geo database update"
                );
            }
        }
    }
    applied
}

fn local_geo_file_sha256(dir: &Path, file: &GeoFile) -> Option<String> {
    let path = find_geo_file_in_dir(dir, file)?;
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_GEO_FILE_BYTES {
        return None;
    }
    let data = std::fs::read(&path).ok()?;
    Some(hex_digest(&data))
}

impl GeoDataState {
    /// Returns the overall completion in percent while downloading, if it can be computed.
    pub fn progress_percent(&self) -> Option<u8> {
        let Self::Downloading {
            index,
            count,
            received_bytes,
            total_bytes,
            ..
        } = self
        else {
            return None;
        };
        let count = u64::from((*count).max(1));
        let within = match total_bytes {
            Some(total) if *total > 0 => (*received_bytes).min(*total) * 100 / total,
            _ => 0,
        };
        let percent = (u64::from(*index) * 100 + within) / count;
        Some(u8::try_from(percent.min(100)).unwrap_or(100))
    }
}

/// Returns the geo databases required to load `compiled_yaml` (the final runtime config).
///
/// Detects `GEOIP` / `SRC-GEOIP`, `GEOSITE`, and `IP-ASN` / `SRC-IP-ASN` matchers in `rules`,
/// `sub-rules`, and inline `rule-providers` payloads (including nested logical `AND`/`OR`/`NOT`
/// rules), `geosite:` / `geoip:` references in the `dns` section, and DNS `fallback-filter.geoip`
/// (which Mihomo defaults to `true` whenever `dns.fallback` is non-empty). `geodata-mode: true`
/// switches GEOIP to `GeoIP.dat`.
pub fn required_geo_files(compiled_yaml: &str) -> Vec<GeoFile> {
    let Ok(root) = serde_yaml_ng::from_str::<Value>(compiled_yaml) else {
        return Vec::new();
    };
    let geodata_mode = root
        .get("geodata-mode")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut needs_ip = false;
    let mut needs_site = false;
    let mut needs_asn = false;

    let mut scan_rule = |rule: &str| {
        scan_rule_for_geo(rule, &mut needs_ip, &mut needs_site, &mut needs_asn);
    };
    if let Some(rules) = root.get("rules").and_then(Value::as_sequence) {
        rules
            .iter()
            .filter_map(Value::as_str)
            .for_each(&mut scan_rule);
    }
    if let Some(sub_rules) = root.get("sub-rules").and_then(Value::as_mapping) {
        sub_rules
            .values()
            .filter_map(Value::as_sequence)
            .flatten()
            .filter_map(Value::as_str)
            .for_each(&mut scan_rule);
    }
    if let Some(rule_providers) = root.get("rule-providers").and_then(Value::as_mapping) {
        for provider in rule_providers.values() {
            if let Some(payload) = provider.get("payload").and_then(Value::as_sequence) {
                payload
                    .iter()
                    .filter_map(Value::as_str)
                    .for_each(&mut scan_rule);
            }
        }
    }

    if let Some(dns) = root.get("dns")
        && dns.get("enable").and_then(Value::as_bool) != Some(false)
    {
        let has_fallback = dns
            .get("fallback")
            .and_then(Value::as_sequence)
            .is_some_and(|list| !list.is_empty());
        let fallback_geoip = dns
            .get("fallback-filter")
            .and_then(|filter| filter.get("geoip"))
            .and_then(Value::as_bool);
        if fallback_geoip.unwrap_or(has_fallback) {
            needs_ip = true;
        }
        scan_dns_value_for_geo(dns, &mut needs_ip, &mut needs_site);
        if dns
            .get("fallback-filter")
            .and_then(|filter| filter.get("geosite"))
            .and_then(Value::as_sequence)
            .is_some_and(|list| !list.is_empty())
        {
            needs_site = true;
        }
    }

    let mut files = Vec::new();
    if needs_ip {
        files.push(if geodata_mode {
            GEO_GEOIP_DAT
        } else {
            GEO_COUNTRY_MMDB
        });
    }
    if needs_site {
        files.push(GEO_GEOSITE_DAT);
    }
    if needs_asn {
        files.push(GEO_ASN_MMDB);
    }
    files
}

/// Recursively scans a Mihomo `dns` YAML tree for string references containing `geosite:` or
/// `geoip:` (for example `nameserver-policy` keys such as `'geosite:cn'` or `fake-ip-filter`
/// entries) without falsely matching YAML keys like `fallback-filter.geoip: false`.
fn scan_dns_value_for_geo(val: &Value, needs_ip: &mut bool, needs_site: &mut bool) {
    match val {
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            if lower.contains("geosite:") {
                *needs_site = true;
            }
            if lower.contains("geoip:") {
                *needs_ip = true;
            }
        }
        Value::Sequence(seq) => {
            for item in seq {
                scan_dns_value_for_geo(item, needs_ip, needs_site);
            }
        }
        Value::Mapping(map) => {
            for (k, v) in map {
                scan_dns_value_for_geo(k, needs_ip, needs_site);
                scan_dns_value_for_geo(v, needs_ip, needs_site);
            }
        }
        _ => {}
    }
}

fn scan_rule_for_geo(rule: &str, needs_ip: &mut bool, needs_site: &mut bool, needs_asn: &mut bool) {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return;
    }
    let Some((raw_kind, rest)) = trimmed.split_once(',') else {
        return;
    };
    let kind = raw_kind.trim().to_ascii_uppercase();
    match kind.as_str() {
        "GEOIP" | "SRC-GEOIP" => *needs_ip = true,
        "GEOSITE" => *needs_site = true,
        "IP-ASN" | "SRC-IP-ASN" => *needs_asn = true,
        "AND" | "OR" | "NOT" => {
            scan_logical_payload(rest, needs_ip, needs_site, needs_asn);
        }
        _ => {}
    }
}

fn scan_logical_payload(
    payload: &str,
    needs_ip: &mut bool,
    needs_site: &mut bool,
    needs_asn: &mut bool,
) {
    let trimmed = payload.trim();
    let Some(start_rel) = trimmed.find('(') else {
        return;
    };
    let bytes = trimmed.as_bytes();
    let mut depth = 0usize;
    let mut end_rel = None;
    for (idx, &b) in bytes.iter().enumerate().skip(start_rel) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end_rel = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end_rel) = end_rel else {
        return;
    };
    let inner = trimmed[start_rel + 1..end_rel].trim();
    if inner.is_empty() {
        return;
    }

    // Split top-level parenthesized sub-expressions like `(GEOSITE,cn),(NETWORK,udp)`.
    let mut sub_depth = 0usize;
    let mut sub_start = None;
    let mut found_group = false;
    for (idx, &b) in inner.as_bytes().iter().enumerate() {
        match b {
            b'(' => {
                if sub_depth == 0 {
                    sub_start = Some(idx + 1);
                }
                sub_depth += 1;
            }
            b')' if sub_depth > 0 => {
                sub_depth -= 1;
                if sub_depth == 0
                    && let Some(start) = sub_start.take()
                {
                    found_group = true;
                    let candidate = inner[start..idx].trim();
                    if candidate.starts_with('(') {
                        scan_logical_payload(candidate, needs_ip, needs_site, needs_asn);
                    } else {
                        scan_rule_for_geo(candidate, needs_ip, needs_site, needs_asn);
                    }
                }
            }
            _ => {}
        }
    }

    if !found_group {
        scan_rule_for_geo(inner, needs_ip, needs_site, needs_asn);
    }
}

/// Returns `true` when `file` (or its lower-case variant Mihomo also accepts) exists in `dir`.
pub fn geo_file_present(dir: &Path, file: &GeoFile) -> bool {
    let candidates = [
        file.name.to_owned(),
        file.name.to_ascii_lowercase(),
        file.upstream.to_owned(),
    ];
    candidates.iter().any(|name| {
        std::fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    })
}

/// Returns the subset of `required` missing from `dir`.
pub fn missing_geo_files(dir: &Path, required: &[GeoFile]) -> Vec<GeoFile> {
    required
        .iter()
        .filter(|file| !geo_file_present(dir, file))
        .copied()
        .collect()
}

/// Returns `true` when every geo database Verve knows about is already present in `dir`.
pub fn all_geo_files_present(dir: &Path) -> bool {
    ALL_GEO_FILES.iter().all(|file| geo_file_present(dir, file))
}

fn find_geo_file_in_dir(dir: &Path, file: &GeoFile) -> Option<PathBuf> {
    let candidates = [
        file.name.to_owned(),
        file.name.to_ascii_lowercase(),
        file.upstream.to_owned(),
    ];
    candidates.into_iter().find_map(|name| {
        let path = dir.join(name);
        std::fs::metadata(&path)
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            .then_some(path)
    })
}

/// Copies any requested geo databases that are missing from `runtime_dir` out of `bundled_dir`.
///
/// Existing files in `runtime_dir` are never overwritten so user-updated databases are preserved.
/// Each candidate file is size-bounded and format-checked before being written atomically;
/// missing or corrupt bundled files are skipped with a warning so online fallback can still fetch
/// them. Returns the number of files written.
pub fn seed_missing_geo_files(bundled_dir: &Path, runtime_dir: &Path, files: &[GeoFile]) -> usize {
    if !bundled_dir.is_dir() {
        return 0;
    }
    let mut seeded = 0;
    for file in files {
        if geo_file_present(runtime_dir, file) {
            continue;
        }
        let Some(source) = find_geo_file_in_dir(bundled_dir, file) else {
            continue;
        };
        let meta = match std::fs::metadata(&source) {
            Ok(meta) => meta,
            Err(err) => {
                tracing::warn!(file = file.name, source = %source.display(), error = %err, "failed to stat bundled geo database");
                continue;
            }
        };
        if meta.len() == 0 || meta.len() > MAX_GEO_FILE_BYTES {
            tracing::warn!(
                file = file.name,
                source = %source.display(),
                bytes = meta.len(),
                "bundled geo database size out of bounds; skipping"
            );
            continue;
        }
        let data = match std::fs::read(&source) {
            Ok(data) => data,
            Err(err) => {
                tracing::warn!(file = file.name, source = %source.display(), error = %err, "failed to read bundled geo database");
                continue;
            }
        };
        if let Err(err) = check_format(file, &data) {
            tracing::warn!(file = file.name, source = %source.display(), error = %err, "bundled geo database failed format check; skipping");
            continue;
        }
        let target = runtime_dir.join(file.name);
        match atomic_write_bytes(&target, &data) {
            Ok(()) => {
                tracing::info!(
                    file = file.name,
                    source = %source.display(),
                    "seeded missing geo database from bundled resources"
                );
                seeded += 1;
            }
            Err(err) => {
                tracing::warn!(file = file.name, target = %target.display(), error = %err, "failed to seed bundled geo database");
            }
        }
    }
    seeded
}

/// Bounded, checksum-verified downloader for `meta-rules-dat` and custom `geox-url` geo databases.
///
/// Routes requests through `KernelProxy -> OsProxy -> Direct(DirectBypass) -> Direct` using
/// the shared outbound HTTP route fallback helper so dynamic OS proxy changes and TUN
/// physical-interface bypass are always respected.
#[derive(Debug, Clone)]
pub struct GeoDataDownloader {
    sources: Vec<String>,
}

enum GeoFetchError {
    Transport(String),
    Fatal(String),
}

enum GeoFetchOutcome {
    Downloaded(Vec<u8>),
    SkippedUpToDate,
}

const GEO_USER_AGENT: &str = concat!("verve/", env!("CARGO_PKG_VERSION"));

impl GeoDataDownloader {
    /// Creates a downloader trying `sources` (release base URLs) in order.
    ///
    /// Loopback-only source lists (local mirrors and tests) bypass any configured HTTP proxy.
    /// Remote sources try any supplied running kernel proxy first, then the live OS system proxy,
    /// then TUN-aware [`DirectBypass`], and finally an explicit direct (`.no_proxy()`) fallback.
    pub fn new(sources: Vec<String>) -> Result<Self, CoreError> {
        Ok(Self { sources })
    }

    /// Downloads every file in `files` into `dir`, reporting progress through `on_progress`.
    ///
    /// Each file tries all sources in order; one failing file does not stop the others. Returns
    /// the number of files written, or an error summarizing every file that could not be fetched.
    pub async fn download_missing(
        &self,
        dir: &Path,
        files: &[GeoFile],
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<usize, CoreError> {
        self.download_missing_with_options(dir, files, None, None, on_progress)
            .await
    }

    /// Like [`Self::download_missing`], optionally trying a running local Mihomo kernel proxy
    /// (`http://127.0.0.1:<port>` + optional Basic credentials) before falling back to OS proxy
    /// and direct (`.no_proxy()`) routes.
    pub async fn download_missing_with_proxy(
        &self,
        dir: &Path,
        files: &[GeoFile],
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<usize, CoreError> {
        self.download_missing_with_options(dir, files, kernel_proxy, None, on_progress)
            .await
    }

    /// Like [`Self::download_missing_with_proxy`], additionally applying `direct_bypass` when TUN
    /// is active so direct fallback traffic leaves through the physical interface.
    pub async fn download_missing_with_options(
        &self,
        dir: &Path,
        files: &[GeoFile],
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        direct_bypass: Option<&DirectBypass>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<usize, CoreError> {
        let batch = self
            .update_geo_files_inner(
                dir,
                files,
                &CustomGeoxUrls::default(),
                false,
                kernel_proxy,
                direct_bypass,
                on_progress,
            )
            .await?;
        if batch.errors.is_empty() {
            Ok(batch.summary.updated + batch.summary.staged_pending)
        } else {
            Err(CoreError::GeoData(batch.errors.join(" | ")))
        }
    }

    /// Updates `files` inside `dir` with SHA-256 incremental skip (for default dual-source files),
    /// custom `geox-url` coordination, `DirectBypass` routing, and `.pending` fallback on file lock.
    pub async fn update_geo_files(
        &self,
        dir: &Path,
        files: &[GeoFile],
        custom_geox: &CustomGeoxUrls,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        direct_bypass: Option<&DirectBypass>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoDataUpdateSummary, CoreError> {
        let batch = self
            .update_geo_files_inner(
                dir,
                files,
                custom_geox,
                true,
                kernel_proxy,
                direct_bypass,
                on_progress,
            )
            .await?;
        if batch.errors.is_empty() {
            Ok(batch.summary)
        } else {
            Err(CoreError::GeoData(batch.errors.join(" | ")))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_geo_files_inner(
        &self,
        dir: &Path,
        files: &[GeoFile],
        custom_geox: &CustomGeoxUrls,
        incremental_sha_skip: bool,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        direct_bypass: Option<&DirectBypass>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoUpdateBatchOutcome, CoreError> {
        let needs_default_sources = files
            .iter()
            .any(|file| custom_geox.custom_url_for(file).is_none());
        if needs_default_sources && self.sources.is_empty() {
            return Err(CoreError::GeoData(
                "no geo data download source configured".into(),
            ));
        }

        let count = u32::try_from(files.len()).unwrap_or(u32::MAX);
        let mut summary = GeoDataUpdateSummary::default();
        let mut errors = Vec::new();
        let mut custom_geox_failed = false;

        for (index, file) in files.iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let local_sha = if incremental_sha_skip {
                let dir_owned = dir.to_path_buf();
                let file_copy = *file;
                tokio::task::spawn_blocking(move || local_geo_file_sha256(&dir_owned, &file_copy))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let fetch_res = if let Some(custom_url) = custom_geox.custom_url_for(file) {
                summary.used_custom_geox_url = true;
                self.fetch_custom_across_routes(
                    custom_url,
                    file,
                    local_sha.as_deref(),
                    index,
                    count,
                    kernel_proxy,
                    direct_bypass,
                    on_progress,
                )
                .await
                .inspect_err(|_| {
                    custom_geox_failed = true;
                })
            } else {
                let mut file_errors = Vec::new();
                let mut outcome = None;
                for source in &self.sources {
                    match self
                        .fetch_verified_across_routes(
                            source,
                            file,
                            local_sha.as_deref(),
                            index,
                            count,
                            kernel_proxy,
                            direct_bypass,
                            on_progress,
                        )
                        .await
                    {
                        Ok(res) => {
                            outcome = Some(res);
                            break;
                        }
                        Err(err) => {
                            tracing::warn!(
                                file = file.name,
                                source,
                                error = %err,
                                "geo data download attempt failed"
                            );
                            file_errors.push(err);
                        }
                    }
                }
                outcome.ok_or_else(|| file_errors.join("; "))
            };

            match fetch_res {
                Ok(GeoFetchOutcome::SkippedUpToDate) => {
                    tracing::debug!(file = file.name, "geo database already up to date; skipped");
                    summary.skipped_up_to_date += 1;
                }
                Ok(GeoFetchOutcome::Downloaded(bytes)) => {
                    let dir_owned = dir.to_path_buf();
                    let file_copy = *file;
                    match tokio::task::spawn_blocking(move || {
                        write_geo_file_or_pending(&dir_owned, &file_copy, &bytes)
                    })
                    .await
                    {
                        Ok(Ok(GeoWriteOutcome::Written)) => summary.updated += 1,
                        Ok(Ok(GeoWriteOutcome::StagedPending)) => summary.staged_pending += 1,
                        Ok(Err(err)) => errors.push(format!("{}: {err}", file.name)),
                        Err(err) => {
                            errors.push(format!("{}: write task failed: {err}", file.name));
                        }
                    }
                }
                Err(err) => {
                    errors.push(format!("{}: {err}", file.name));
                }
            }
        }

        Ok(GeoUpdateBatchOutcome {
            summary,
            errors,
            custom_geox_failed,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_custom_across_routes(
        &self,
        url: &str,
        file: &GeoFile,
        local_sha: Option<&str>,
        index: u32,
        count: u32,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        direct_bypass: Option<&DirectBypass>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoFetchOutcome, String> {
        let routes = build_outbound_routes(url, kernel_proxy, direct_bypass, true);
        let mut last_err = None;
        for route in &routes {
            match self
                .fetch_custom_on_route(route, url, file, local_sha, index, count, on_progress)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(GeoFetchError::Fatal(msg)) => return Err(msg),
                Err(GeoFetchError::Transport(msg)) => last_err = Some(msg),
            }
        }
        Err(last_err.unwrap_or_else(|| format!("failed to fetch {} from {url}", file.name)))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_custom_on_route(
        &self,
        route: &OutboundRoute<'_>,
        url: &str,
        file: &GeoFile,
        local_sha: Option<&str>,
        index: u32,
        count: u32,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoFetchOutcome, GeoFetchError> {
        let progress = |received_bytes: u64, total_bytes: Option<u64>| GeoDataState::Downloading {
            file: file.name.to_owned(),
            index,
            count,
            received_bytes,
            total_bytes,
        };
        on_progress(progress(0, None));
        let mut last_sent = 0_u64;
        let mut report = |received: u64, total: Option<u64>| {
            if received >= last_sent + PROGRESS_STEP_BYTES || Some(received) == total {
                last_sent = received;
                on_progress(progress(received, total));
            }
        };
        let data = self
            .get_bounded_on_route(route, url, FILE_TIMEOUT, MAX_GEO_FILE_BYTES, &mut report)
            .await?;
        check_format(file, &data).map_err(GeoFetchError::Fatal)?;
        if let Some(existing) = local_sha
            && hex_digest(&data).eq_ignore_ascii_case(existing)
        {
            return Ok(GeoFetchOutcome::SkippedUpToDate);
        }
        Ok(GeoFetchOutcome::Downloaded(data))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_verified_across_routes(
        &self,
        source: &str,
        file: &GeoFile,
        local_sha: Option<&str>,
        index: u32,
        count: u32,
        kernel_proxy: Option<(&str, Option<&ProxyCredentials>)>,
        direct_bypass: Option<&DirectBypass>,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoFetchOutcome, String> {
        let routes = if is_loopback_url(source) {
            vec![OutboundRoute::Direct]
        } else {
            build_outbound_routes(source, kernel_proxy, direct_bypass, true)
        };

        let mut last_err = None;
        for route in &routes {
            match self
                .fetch_verified(route, source, file, local_sha, index, count, on_progress)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(GeoFetchError::Fatal(msg)) => return Err(msg),
                Err(GeoFetchError::Transport(msg)) => {
                    last_err = Some(msg);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| format!("failed to fetch {} from {source}", file.name)))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_verified(
        &self,
        route: &OutboundRoute<'_>,
        source: &str,
        file: &GeoFile,
        local_sha: Option<&str>,
        index: u32,
        count: u32,
        on_progress: &(dyn Fn(GeoDataState) + Send + Sync),
    ) -> Result<GeoFetchOutcome, GeoFetchError> {
        let base = source.trim_end_matches('/');
        let url = format!("{base}/{}", file.upstream);
        let sum_text = self
            .get_bounded_on_route(
                route,
                &format!("{url}.sha256sum"),
                SUM_TIMEOUT,
                MAX_SUM_BYTES,
                &mut |_, _| {},
            )
            .await?;
        let expected = parse_sha256sum(&String::from_utf8_lossy(&sum_text), file.upstream)
            .ok_or_else(|| {
                GeoFetchError::Fatal(format!(
                    "{}.sha256sum does not contain a SHA-256 digest",
                    file.upstream
                ))
            })?;

        if let Some(existing) = local_sha
            && existing.eq_ignore_ascii_case(&expected)
        {
            return Ok(GeoFetchOutcome::SkippedUpToDate);
        }

        let progress = |received_bytes: u64, total_bytes: Option<u64>| GeoDataState::Downloading {
            file: file.name.to_owned(),
            index,
            count,
            received_bytes,
            total_bytes,
        };
        on_progress(progress(0, None));
        let mut last_sent = 0_u64;
        let mut report = |received: u64, total: Option<u64>| {
            if received >= last_sent + PROGRESS_STEP_BYTES || Some(received) == total {
                last_sent = received;
                on_progress(progress(received, total));
            }
        };
        let data = self
            .get_bounded_on_route(route, &url, FILE_TIMEOUT, MAX_GEO_FILE_BYTES, &mut report)
            .await?;

        let actual = hex_digest(&data);
        if !actual.eq_ignore_ascii_case(&expected) {
            return Err(GeoFetchError::Fatal(format!(
                "SHA-256 mismatch for {} (expected {expected}, got {actual})",
                file.upstream
            )));
        }
        check_format(file, &data).map_err(GeoFetchError::Fatal)?;
        Ok(GeoFetchOutcome::Downloaded(data))
    }

    /// Streams `url` into memory over `route`, enforcing `timeout` and the `max_bytes` cap.
    async fn get_bounded_on_route(
        &self,
        route: &OutboundRoute<'_>,
        url: &str,
        timeout: Duration,
        max_bytes: u64,
        on_chunk: &mut (dyn FnMut(u64, Option<u64>) + Send),
    ) -> Result<Vec<u8>, GeoFetchError> {
        let fetch = async {
            let mut response =
                send_get_on_route(url, GEO_USER_AGENT, None, Some(CONNECT_TIMEOUT), &[], route)
                    .await
                    .map_err(|err| {
                        GeoFetchError::Transport(format!(
                            "request to {url} failed: {}",
                            format_reqwest_error(err)
                        ))
                    })?;
            if !response.status().is_success() {
                let status = response.status();
                let msg = format!("{url} returned HTTP {status}");
                if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED
                    || status.is_server_error()
                {
                    return Err(GeoFetchError::Transport(msg));
                }
                return Err(GeoFetchError::Fatal(msg));
            }
            let total = response.content_length();
            if total.is_some_and(|len| len > max_bytes) {
                return Err(GeoFetchError::Fatal(format!(
                    "{url} is larger than the {max_bytes}-byte limit"
                )));
            }
            let capacity = usize::try_from(total.unwrap_or(0).min(max_bytes)).unwrap_or(0);
            let mut body = Vec::with_capacity(capacity);
            while let Some(chunk) = response.chunk().await.map_err(|err| {
                GeoFetchError::Transport(format!(
                    "reading {url} failed: {}",
                    format_reqwest_error(err)
                ))
            })? {
                let next_len = body.len() as u64 + chunk.len() as u64;
                if next_len > max_bytes {
                    return Err(GeoFetchError::Fatal(format!(
                        "{url} exceeded the {max_bytes}-byte limit"
                    )));
                }
                body.extend_from_slice(&chunk);
                on_chunk(next_len, total);
            }
            Ok(body)
        };
        tokio::time::timeout(timeout, fetch).await.map_err(|_| {
            GeoFetchError::Transport(format!("{url} timed out after {}s", timeout.as_secs()))
        })?
    }
}

/// Parses a `sha256sum`-style checksum file and returns the digest for `file_name` (or the only
/// digest present).
pub fn parse_sha256sum(text: &str, file_name: &str) -> Option<String> {
    let mut first = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(digest) = parts.next() else {
            continue;
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name = parts.next().map(|n| n.trim_start_matches('*'));
        if name.is_some_and(|n| n.rsplit(['/', '\\']).next() == Some(file_name)) {
            return Some(digest.to_ascii_lowercase());
        }
        first.get_or_insert_with(|| digest.to_ascii_lowercase());
    }
    first
}

fn hex_digest(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Cheap format sanity check that rejects HTML error pages or truncated files.
fn check_format(file: &GeoFile, data: &[u8]) -> Result<(), String> {
    let ok = match file.format {
        GeoFormat::Mmdb => {
            let tail = &data[data.len().saturating_sub(MMDB_METADATA_MAX)..];
            tail.windows(MMDB_MARKER.len()).any(|w| w == MMDB_MARKER)
        }
        // A protobuf list starts with field 1 (length-delimited): tag byte 0x0A.
        GeoFormat::Dat => data.first() == Some(&0x0A),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{} is not a valid geo database", file.upstream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_required_geo_files_from_rules_and_dns() {
        let yaml = r"
rules:
  - DOMAIN-SUFFIX,example.com,DIRECT
  - AND,((GEOSITE,cn),(NETWORK,udp)),DIRECT
  - MATCH,PROXY
dns:
  fallback-filter:
    geoip: true
";
        assert_eq!(
            required_geo_files(yaml),
            vec![GEO_COUNTRY_MMDB, GEO_GEOSITE_DAT]
        );

        let yaml = "geodata-mode: true\nrules:\n  - SRC-GEOIP,cn,DIRECT\n  - IP-ASN,13335,DIRECT\n";
        assert_eq!(required_geo_files(yaml), vec![GEO_GEOIP_DAT, GEO_ASN_MMDB]);

        let yaml =
            "rules:\n  - MATCH,DIRECT\ndns:\n  nameserver-policy:\n    'geosite:cn': 223.5.5.5\n";
        assert_eq!(required_geo_files(yaml), vec![GEO_GEOSITE_DAT]);

        let yaml = "sub-rules:\n  inner:\n    - GEOIP,LAN,DIRECT\nrules:\n  - MATCH,DIRECT\n";
        assert_eq!(required_geo_files(yaml), vec![GEO_COUNTRY_MMDB]);

        assert!(required_geo_files("rules:\n  - MATCH,DIRECT\n").is_empty());
        assert!(required_geo_files(": not yaml").is_empty());
    }

    #[test]
    fn parses_sha256sum_files() {
        let digest = "a".repeat(64);
        assert_eq!(
            parse_sha256sum(&format!("{digest}  geoip.dat\n"), "geoip.dat"),
            Some(digest.clone())
        );
        assert_eq!(
            parse_sha256sum(&format!("{digest} *dist/geoip.dat"), "geoip.dat"),
            Some(digest.clone())
        );
        assert_eq!(parse_sha256sum(&digest, "geoip.dat"), Some(digest));
        assert_eq!(parse_sha256sum("not-a-digest geoip.dat", "geoip.dat"), None);
    }

    #[test]
    fn progress_percent_spans_all_files() {
        let state = GeoDataState::Downloading {
            file: "GeoSite.dat".into(),
            index: 1,
            count: 2,
            received_bytes: 50,
            total_bytes: Some(100),
        };
        assert_eq!(state.progress_percent(), Some(75));
        assert_eq!(GeoDataState::Idle.progress_percent(), None);
    }

    #[test]
    fn format_check_rejects_html_error_pages() {
        assert!(check_format(&GEO_GEOSITE_DAT, b"<html>").is_err());
        assert!(check_format(&GEO_GEOSITE_DAT, b"\x0a\x02cn").is_ok());
        let mut mmdb = vec![0_u8; 32];
        mmdb.extend_from_slice(MMDB_MARKER);
        assert!(check_format(&GEO_COUNTRY_MMDB, &mmdb).is_ok());
        assert!(check_format(&GEO_COUNTRY_MMDB, b"\x0a").is_err());
    }

    #[test]
    fn seeds_missing_bundled_geo_files_without_overwriting_existing() {
        let bundled = tempfile::tempdir().expect("bundled dir");
        let runtime = tempfile::tempdir().expect("runtime dir");

        let mut country = vec![1_u8; 32];
        country.extend_from_slice(MMDB_MARKER);
        let geosite = b"\x0a\x04\x0a\x02cn".to_vec();
        let geoip_existing = b"\x0a\x04\x0a\x02us".to_vec();
        let geoip_bundled = b"\x0a\x04\x0a\x02jp".to_vec();

        // Write valid bundled files (including upstream-named fallback for Country.mmdb)
        // plus one corrupt file (ASN.mmdb) that must be skipped.
        std::fs::write(bundled.path().join("geoip.metadb"), &country).unwrap();
        std::fs::write(bundled.path().join("GeoSite.dat"), &geosite).unwrap();
        std::fs::write(bundled.path().join("GeoIP.dat"), &geoip_bundled).unwrap();
        std::fs::write(bundled.path().join("ASN.mmdb"), b"<html>error</html>").unwrap();

        // Pre-populate GeoIP.dat in runtime_dir to verify existing files are never overwritten.
        std::fs::write(runtime.path().join("GeoIP.dat"), &geoip_existing).unwrap();

        let seeded = seed_missing_geo_files(bundled.path(), runtime.path(), &ALL_GEO_FILES);
        assert_eq!(seeded, 2);
        assert_eq!(
            std::fs::read(runtime.path().join("Country.mmdb")).unwrap(),
            country
        );
        assert_eq!(
            std::fs::read(runtime.path().join("GeoSite.dat")).unwrap(),
            geosite
        );
        assert_eq!(
            std::fs::read(runtime.path().join("GeoIP.dat")).unwrap(),
            geoip_existing
        );
        assert!(!runtime.path().join("ASN.mmdb").exists());

        // Missing bundled directory is a clean no-op.
        let nonexistent = bundled.path().join("does-not-exist");
        assert_eq!(
            seed_missing_geo_files(&nonexistent, runtime.path(), &ALL_GEO_FILES),
            0
        );
    }
    /// Serves `routes` (path -> body) over loopback HTTP/1.1 until the returned task is aborted.
    async fn serve(
        routes: std::collections::HashMap<String, Vec<u8>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let routes = std::sync::Arc::new(routes);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let routes = std::sync::Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&req);
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let (status, body) = match routes.get(&path) {
                        Some(body) => ("200 OK", body.clone()),
                        None => ("404 Not Found", b"missing".to_vec()),
                    };
                    let mut resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    resp.extend_from_slice(&body);
                    let _ = sock.write_all(&resp).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn downloads_verifies_and_falls_back_to_the_mirror() {
        let site = b"\x0a\x04\x0a\x02cn".to_vec();
        let mut mmdb = vec![1_u8; 64];
        mmdb.extend_from_slice(MMDB_MARKER);

        let mut routes = std::collections::HashMap::new();
        // Primary source: checksum of geosite is wrong, mmdb is missing entirely.
        routes.insert(
            "/primary/geosite.dat.sha256sum".to_owned(),
            format!("{}  geosite.dat\n", "0".repeat(64)).into_bytes(),
        );
        routes.insert("/primary/geosite.dat".to_owned(), site.clone());
        // Mirror: correct data for both.
        routes.insert(
            "/mirror/geosite.dat.sha256sum".to_owned(),
            format!("{}  geosite.dat\n", hex_digest(&site)).into_bytes(),
        );
        routes.insert("/mirror/geosite.dat".to_owned(), site.clone());
        routes.insert(
            "/mirror/geoip.metadb.sha256sum".to_owned(),
            hex_digest(&mmdb).into_bytes(),
        );
        routes.insert("/mirror/geoip.metadb".to_owned(), mmdb.clone());
        let (base, server) = serve(routes).await;

        let dir = tempfile::tempdir().expect("tempdir");
        let downloader =
            GeoDataDownloader::new(vec![format!("{base}/primary"), format!("{base}/mirror")])
                .expect("downloader");
        let states = std::sync::Mutex::new(Vec::new());
        let written = tokio::time::timeout(
            Duration::from_secs(20),
            downloader.download_missing(
                dir.path(),
                &[GEO_COUNTRY_MMDB, GEO_GEOSITE_DAT],
                &|state| states.lock().unwrap().push(state),
            ),
        )
        .await
        .expect("download must finish in time")
        .expect("mirror fallback must succeed");
        assert_eq!(written, 2);
        assert_eq!(std::fs::read(dir.path().join("GeoSite.dat")).unwrap(), site);
        assert_eq!(
            std::fs::read(dir.path().join("Country.mmdb")).unwrap(),
            mmdb
        );
        assert!(missing_geo_files(dir.path(), &[GEO_COUNTRY_MMDB, GEO_GEOSITE_DAT]).is_empty());
        assert!(
            states.lock().unwrap().iter().any(
                |s| matches!(s, GeoDataState::Downloading { file, .. } if file == "GeoSite.dat")
            )
        );

        // A source serving a corrupted file is rejected and nothing is written.
        let bad_dir = tempfile::tempdir().expect("tempdir");
        let only_primary =
            GeoDataDownloader::new(vec![format!("{base}/primary")]).expect("downloader");
        let err = tokio::time::timeout(
            Duration::from_secs(20),
            only_primary.download_missing(bad_dir.path(), &[GEO_GEOSITE_DAT], &|_| {}),
        )
        .await
        .expect("download must finish in time")
        .expect_err("checksum mismatch must fail");
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");
        assert!(!bad_dir.path().join("GeoSite.dat").exists());

        server.abort();
    }

    #[test]
    fn required_geo_files_exact_rule_types_dns_fallback_default_and_rule_providers() {
        // 1. Substring in DOMAIN-KEYWORD / DOMAIN must NOT trigger GeoIP / GeoSite.
        let non_geo = "\
rules:
  - DOMAIN-KEYWORD,geoip,DIRECT
  - DOMAIN,my-geosite.example.com,PROXY
  - MATCH,DIRECT
";
        assert!(required_geo_files(non_geo).is_empty());

        // 2. dns.fallback without explicit fallback-filter.geoip defaults geoip to true.
        let dns_fallback_default = "\
dns:
  enable: true
  nameserver: [223.5.5.5]
  fallback: [https://1.1.1.1/dns-query]
rules:
  - MATCH,DIRECT
";
        assert_eq!(
            required_geo_files(dns_fallback_default),
            vec![GEO_COUNTRY_MMDB]
        );

        // 3. Explicit fallback-filter.geoip: false disables GeoIP requirement.
        let dns_fallback_disabled = "\
dns:
  enable: true
  nameserver: [223.5.5.5]
  fallback: [https://1.1.1.1/dns-query]
  fallback-filter:
    geoip: false
rules:
  - MATCH,DIRECT
";
        assert!(required_geo_files(dns_fallback_disabled).is_empty());

        // 4. Nested logical rules (AND/OR/NOT) and inline rule-providers payload are detected.
        let nested_and_provider = "\
rule-providers:
  inline-geo:
    type: inline
    behavior: classical
    payload:
      - GEOSITE,cn
rules:
  - AND,((GEOIP,CN),(DOMAIN,example.com)),DIRECT
  - MATCH,PROXY
";
        let files = required_geo_files(nested_and_provider);
        assert!(files.contains(&GEO_COUNTRY_MMDB));
        assert!(files.contains(&GEO_GEOSITE_DAT));
    }

    #[test]
    fn detect_custom_geox_urls_ignores_defaults_and_captures_custom_sources() {
        let default_yaml = "\
geox-url:
  mmdb: https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/geoip.metadb
  geosite: https://cdn.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/geosite.dat
";
        assert!(detect_custom_geox_urls(default_yaml).is_empty());

        let custom_yaml = "\
geox-url:
  geoip: https://mirror.example.com/loyalsoldier/geoip.dat
  geosite: https://mirror.example.com/loyalsoldier/geosite.dat
  mmdb: https://github.com/MetaCubeX/meta-rules-dat/releases/download/latest/country.mmdb
";
        let custom = detect_custom_geox_urls(custom_yaml);
        assert_eq!(custom.mmdb, None);
        assert_eq!(
            custom.custom_url_for(&GEO_GEOIP_DAT),
            Some("https://mirror.example.com/loyalsoldier/geoip.dat")
        );
        assert_eq!(
            custom.custom_url_for(&GEO_GEOSITE_DAT),
            Some("https://mirror.example.com/loyalsoldier/geosite.dat")
        );
    }

    #[test]
    fn apply_pending_geo_updates_replaces_live_and_discards_corrupt_pending() {
        let dir = tempfile::tempdir().unwrap();
        let valid_dat = b"\x0A\x04test-new-geosite";
        std::fs::write(dir.path().join(GEO_GEOSITE_DAT.name), b"\x0A\x03old").unwrap();
        std::fs::write(pending_geo_path(dir.path(), &GEO_GEOSITE_DAT), valid_dat).unwrap();
        std::fs::write(pending_geo_path(dir.path(), &GEO_ASN_MMDB), b"not-mmdb").unwrap();

        assert_eq!(count_pending_geo_files(dir.path()), 2);
        let applied = apply_pending_geo_updates(dir.path());
        assert_eq!(applied, 1);
        assert_eq!(count_pending_geo_files(dir.path()), 0);
        assert_eq!(
            std::fs::read(dir.path().join(GEO_GEOSITE_DAT.name)).unwrap(),
            valid_dat
        );
        assert!(!pending_geo_path(dir.path(), &GEO_ASN_MMDB).exists());
    }
}
