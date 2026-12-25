//! Sanitized diagnostic preview, ZIP bundle export, and formatted log export.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use verve_config::{
    LocalMachineConfig, REDACTED_PLACEHOLDER, SyncableConfig, atomic_write_bytes, atomic_write_str,
    sanitize_url_credentials_and_query, sanitize_yaml_secrets,
};
use verve_kernel::{LogEntry, LogLevel, ProxyMode};
use verve_sys::{NetworkInterfaceSummary, collect_network_interfaces};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::CoreError;
use crate::http::redact_urls_in_error_text;
use crate::snapshot::{RuntimeFault, RuntimeSlice, ServiceStatus};
use crate::subscription::{FetchDiagnostics, FetchRouteAttempt};
use crate::updater::{UpdateRuntimeState, UpdateStage};

/// Stable installation-mode label recorded in sanitized diagnostics (`installed` vs. `portable`).
pub(crate) const fn install_mode_label(portable: bool) -> &'static str {
    if portable { "portable" } else { "installed" }
}

/// Maximum number of lines retained from the newest rotated log file on disk.
const MAX_DISK_LOG_TAIL_LINES: usize = 300;

/// Maximum raw byte budget read from the tail of the newest rotated log file on disk.
const MAX_DISK_LOG_TAIL_BYTES: usize = 256 * 1024;

/// Severity of an automated connection-quality diagnostic check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionQualitySeverity {
    /// Setting matches recommended low-latency and stability defaults.
    Ok,
    /// Setting may increase latency, handshakes, or connection instability.
    Warning,
}

/// Stable identifier for a built-in connection quality self-check item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionQualityCheckId {
    /// TUN mode and OS System Proxy are enabled simultaneously (double proxying).
    DualTakeover,
    /// TUN mode is enabled with a non-`mips` stack or `strict-route: true`.
    TunStackOrStrictRoute,
    /// `auto_close_connections` is disabled (stale sessions may linger after proxy switch).
    AutoCloseDisabled,
    /// `tcp-concurrent` is disabled (Happy Eyeballs parallel TCP dialing is off).
    TcpConcurrentDisabled,
    /// DNS override is enabled with both `respect-rules: true` and non-empty `fallback`.
    DnsHeavyFallback,
}

impl ConnectionQualityCheckId {
    /// Returns the stable `snake_case` identifier for UI keys and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DualTakeover => "dual_takeover",
            Self::TunStackOrStrictRoute => "tun_stack_or_strict_route",
            Self::AutoCloseDisabled => "auto_close_disabled",
            Self::TcpConcurrentDisabled => "tcp_concurrent_disabled",
            Self::DnsHeavyFallback => "dns_heavy_fallback",
        }
    }
}

/// Result of a single connection quality self-check evaluated during diagnostic preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionQualityCheck {
    /// Stable check identifier for UI localization and telemetry.
    pub id: ConnectionQualityCheckId,
    /// Whether the check passed (`Ok`) or flagged a tuning opportunity (`Warning`).
    pub severity: ConnectionQualitySeverity,
    /// Compact sanitized diagnostic detail string.
    pub detail: String,
}

/// Evaluates Verve's built-in connection quality self-checks against active runtime & config state.
#[must_use]
pub fn evaluate_connection_quality_checks(
    syncable: &SyncableConfig,
    system_proxy_enabled: bool,
    tun_enabled: bool,
) -> Vec<ConnectionQualityCheck> {
    let dual_takeover = if tun_enabled && system_proxy_enabled {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::DualTakeover,
            severity: ConnectionQualitySeverity::Warning,
            detail: "tun=true, system_proxy=true".into(),
        }
    } else {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::DualTakeover,
            severity: ConnectionQualitySeverity::Ok,
            detail: format!("tun={tun_enabled}, system_proxy={system_proxy_enabled}"),
        }
    };

    let tun_stack_check =
        if tun_enabled && (syncable.tun.stack != "mips" || syncable.tun.strict_route) {
            ConnectionQualityCheck {
                id: ConnectionQualityCheckId::TunStackOrStrictRoute,
                severity: ConnectionQualitySeverity::Warning,
                detail: format!(
                    "stack={}, strict_route={}",
                    syncable.tun.stack, syncable.tun.strict_route
                ),
            }
        } else {
            ConnectionQualityCheck {
                id: ConnectionQualityCheckId::TunStackOrStrictRoute,
                severity: ConnectionQualitySeverity::Ok,
                detail: format!(
                    "tun={tun_enabled}, stack={}, strict_route={}",
                    syncable.tun.stack, syncable.tun.strict_route
                ),
            }
        };

    let auto_close = if syncable.auto_close_connections {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::AutoCloseDisabled,
            severity: ConnectionQualitySeverity::Ok,
            detail: "auto_close_connections=true".into(),
        }
    } else {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::AutoCloseDisabled,
            severity: ConnectionQualitySeverity::Warning,
            detail: "auto_close_connections=false".into(),
        }
    };

    let tcp_concurrent = if syncable.tcp_concurrent {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::TcpConcurrentDisabled,
            severity: ConnectionQualitySeverity::Ok,
            detail: "tcp_concurrent=true".into(),
        }
    } else {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::TcpConcurrentDisabled,
            severity: ConnectionQualitySeverity::Warning,
            detail: "tcp_concurrent=false".into(),
        }
    };

    let dns_heavy = if syncable.dns.enabled
        && syncable.dns.respect_rules
        && !syncable.dns.fallback.is_empty()
    {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::DnsHeavyFallback,
            severity: ConnectionQualitySeverity::Warning,
            detail: format!(
                "dns_override=true, respect_rules=true, fallback_count={}",
                syncable.dns.fallback.len()
            ),
        }
    } else {
        ConnectionQualityCheck {
            id: ConnectionQualityCheckId::DnsHeavyFallback,
            severity: ConnectionQualitySeverity::Ok,
            detail: format!(
                "dns_override={}, respect_rules={}, fallback_count={}",
                syncable.dns.enabled,
                syncable.dns.respect_rules,
                syncable.dns.fallback.len()
            ),
        }
    };

    vec![
        dual_takeover,
        tun_stack_check,
        auto_close,
        tcp_concurrent,
        dns_heavy,
    ]
}

/// Requested and observed takeover state captured in the same coordinator turn.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverDiagnostics {
    /// Saved system proxy preference.
    pub proxy_requested: bool,
    /// Whether the system proxy currently routes through Verve.
    pub proxy_observed: bool,
    /// Saved TUN preference.
    pub tun_requested: bool,
    /// Last confirmed TUN state.
    pub tun_observed: bool,
    /// Mihomo has not finished verifying the adapter yet.
    pub tun_verifying: bool,
    /// Whether the kernel is running.
    pub kernel_running: bool,
    /// Installed service version as reported by its local handshake.
    pub service_version: Option<String>,
    /// Current runtime fault with free-form details omitted.
    pub fault: Option<RuntimeFault>,
}

impl TakeoverDiagnostics {
    pub(crate) fn capture(
        config: &SyncableConfig,
        runtime: &RuntimeSlice,
        service_mode: bool,
    ) -> Self {
        let mut fault = runtime.active_fault(service_mode);
        if let Some(f) = &mut fault {
            f.detail = None;
        }
        Self {
            proxy_requested: config.system_proxy_enabled,
            proxy_observed: runtime.system_proxy_enabled,
            tun_requested: config.tun_enabled,
            tun_observed: runtime.tun_enabled,
            tun_verifying: runtime.tun_verifying,
            kernel_running: runtime.kernel_running,
            service_version: runtime.service_version.clone(),
            fault,
        }
    }
}

/// Sanitized diagnostic snapshot suitable for in-app preview and `.zip` bundle export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticPreview {
    /// Local takeover readback and recovery status.
    #[serde(default)]
    pub takeover: TakeoverDiagnostics,
    /// Concise human-readable summary header (version, OS/arch, runtime status, counts).
    pub summary_text: String,
    /// Automated connection quality self-check results evaluated from runtime and syncable config.
    #[serde(default)]
    pub connection_quality_checks: Vec<ConnectionQualityCheck>,
    /// Pretty-printed JSON of sanitized system, runtime, and network interface metadata.
    pub system_info_json: String,
    /// Sanitized local network interface summaries collected from `verve-sys`.
    pub network_interfaces: Vec<NetworkInterfaceSummary>,
    /// Redacted `settings.toml` contents.
    pub redacted_settings_toml: String,
    /// Redacted `local.toml` contents.
    pub redacted_local_toml: String,
    /// Redacted `runtime/active.yaml` contents (empty if no compiled runtime YAML exists).
    pub redacted_active_yaml: String,
    /// Redacted tail of in-memory, application, and `verve-service` logs.
    pub recent_logs_tail: String,
}

/// Snapshot inputs captured on the coordinator loop before running blocking I/O and ZIP creation.
pub(crate) struct DiagnosticBuildInput {
    pub syncable: SyncableConfig,
    pub local: LocalMachineConfig,
    pub runtime_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub takeover: TakeoverDiagnostics,
    pub kernel_version: Option<String>,
    pub proxy_mode: ProxyMode,
    pub mixed_port: u16,
    pub service_status: ServiceStatus,
    pub active_profile_id: Option<String>,
    pub active_profile_name: Option<String>,
    pub has_control_endpoint: bool,
    pub active_connections_count: usize,
    pub closed_connections_count: usize,
    pub rules_count: usize,
    pub logs: VecDeque<LogEntry>,
    pub install_mode: &'static str,
    pub update_state: UpdateRuntimeState,
    pub profile_fetch_diagnostics: BTreeMap<String, FetchDiagnostics>,
}

#[derive(Debug, Serialize)]
struct SystemInfoDocument {
    app_version: &'static str,
    install_mode: &'static str,
    os: &'static str,
    arch: &'static str,
    generated_at_unix_secs: i64,
    runtime: RuntimeDiagnosticInfo,
    update: UpdateDiagnosticInfo,
    counts: CountsDiagnosticInfo,
    connection_quality_checks: Vec<ConnectionQualityCheck>,
    profile_fetch_diagnostics: BTreeMap<String, FetchDiagnostics>,
    network_interfaces: Vec<NetworkInterfaceSummary>,
}

#[derive(Debug, Serialize)]
struct UpdateDiagnosticInfo {
    stage: &'static str,
    latest_version: Option<String>,
    has_update: bool,
    last_checked_unix_secs: Option<i64>,
    last_error: Option<String>,
}

#[derive(Debug, Serialize)]
struct RuntimeDiagnosticInfo {
    takeover: TakeoverDiagnostics,
    kernel_running: bool,
    kernel_version: Option<String>,
    proxy_mode: ProxyMode,
    mixed_port: u16,
    system_proxy_enabled: bool,
    tun_enabled: bool,
    service_status: ServiceStatus,
    active_profile_id: Option<String>,
    active_profile_name: Option<String>,
    has_control_endpoint: bool,
}

#[derive(Debug, Serialize)]
struct CountsDiagnosticInfo {
    profiles: usize,
    active_connections: usize,
    closed_connections: usize,
    rules: usize,
    in_memory_logs: usize,
}

/// Builds a fully sanitized [`DiagnosticPreview`] from coordinator state and on-disk artifacts.
pub(crate) fn build_diagnostic_preview(
    input: DiagnosticBuildInput,
) -> Result<DiagnosticPreview, CoreError> {
    let redacted_settings_toml = input.syncable.to_sanitized_toml_string()?;
    let redacted_local_toml = input.local.to_sanitized_toml_string()?;

    let active_yaml_path = input.runtime_dir.join("active.yaml");
    let raw_active_yaml = match std::fs::read_to_string(&active_yaml_path) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(CoreError::Diagnostics(format!(
                "failed to read `{}`: {err}",
                active_yaml_path.display()
            )));
        }
    };
    let redacted_active_yaml = raw_active_yaml
        .as_deref()
        .map(sanitize_yaml_secrets)
        .unwrap_or_default();

    let network_interfaces = collect_network_interfaces();

    let literal_secrets =
        collect_known_secrets_with_yaml(&input.syncable, &input.local, raw_active_yaml.as_deref());
    let recent_logs_tail =
        build_sanitized_logs_tail(&input.logs, &input.logs_dir, &literal_secrets);

    let connection_quality_checks = evaluate_connection_quality_checks(
        &input.syncable,
        input.takeover.proxy_observed,
        input.takeover.tun_observed,
    );
    let optimal_checks = connection_quality_checks
        .iter()
        .filter(|check| check.severity == ConnectionQualitySeverity::Ok)
        .count();

    let update_last_error = match &input.update_state.stage {
        UpdateStage::Failed { message } => {
            let url_redacted = redact_urls_in_error_text(message);
            Some(
                sanitize_log_text(&url_redacted, &literal_secrets)
                    .trim()
                    .to_owned(),
            )
        }
        _ => None,
    };
    let update_info = UpdateDiagnosticInfo {
        stage: input.update_state.stage.stage_name(),
        latest_version: input
            .update_state
            .latest
            .as_ref()
            .map(|latest| latest.latest_version.clone()),
        has_update: input
            .update_state
            .latest
            .as_ref()
            .is_some_and(|latest| latest.has_update),
        last_checked_unix_secs: input.update_state.last_checked_unix_secs,
        last_error: update_last_error,
    };

    let profile_fetch_diagnostics: BTreeMap<String, FetchDiagnostics> = input
        .profile_fetch_diagnostics
        .into_iter()
        .map(|(profile_id, diag)| {
            let sanitized = FetchDiagnostics {
                used_route: diag.used_route,
                total_duration_ms: diag.total_duration_ms,
                not_modified: diag.not_modified,
                redirect_hops: diag.redirect_hops,
                fetched_at_unix_secs: diag.fetched_at_unix_secs,
                attempts: diag
                    .attempts
                    .into_iter()
                    .map(|attempt| FetchRouteAttempt {
                        route: attempt.route,
                        duration_ms: attempt.duration_ms,
                        succeeded: attempt.succeeded,
                        error: attempt.error.map(|msg| {
                            let url_redacted = redact_urls_in_error_text(&msg);
                            sanitize_log_text(&url_redacted, &literal_secrets)
                                .trim()
                                .to_owned()
                        }),
                    })
                    .collect(),
            };
            (profile_id, sanitized)
        })
        .collect();

    let generated_at_unix_secs = now_unix_secs();
    let doc = SystemInfoDocument {
        app_version: env!("CARGO_PKG_VERSION"),
        install_mode: input.install_mode,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        generated_at_unix_secs,
        runtime: RuntimeDiagnosticInfo {
            takeover: input.takeover.clone(),
            kernel_running: input.takeover.kernel_running,
            kernel_version: input.kernel_version.clone(),
            proxy_mode: input.proxy_mode,
            mixed_port: input.mixed_port,
            system_proxy_enabled: input.takeover.proxy_observed,
            tun_enabled: input.takeover.tun_observed,
            service_status: match &input.service_status {
                ServiceStatus::Unavailable { .. } => ServiceStatus::Unavailable { reason: None },
                status => status.clone(),
            },
            active_profile_id: input.active_profile_id.clone(),
            active_profile_name: input.active_profile_name.clone(),
            has_control_endpoint: input.has_control_endpoint,
        },
        update: update_info,
        counts: CountsDiagnosticInfo {
            profiles: input.syncable.profiles.len(),
            active_connections: input.active_connections_count,
            closed_connections: input.closed_connections_count,
            rules: input.rules_count,
            in_memory_logs: input.logs.len(),
        },
        connection_quality_checks: connection_quality_checks.clone(),
        profile_fetch_diagnostics,
        network_interfaces: network_interfaces.clone(),
    };

    let system_info_json = serde_json::to_string_pretty(&doc).map_err(|err| {
        CoreError::Diagnostics(format!("failed to serialize system-info.json: {err}"))
    })?;

    let update_summary = match &doc.update.last_error {
        Some(err) if !err.is_empty() => format!("{} ({err})", doc.update.stage),
        _ => doc.update.stage.to_owned(),
    };
    let summary_text = format!(
        "Verve {} ({}/{}, {})\nKernel: {} ({})\nMode: {:?} | Mixed Port: {} | System Proxy: {} | TUN: {}\nUpdate: {}\nProfiles: {} | Active Connections: {} | Closed History: {} | Rules: {} | Interfaces: {}\nConnection Quality Self-Check: {}/{} optimal",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        input.install_mode,
        if input.takeover.kernel_running {
            "running"
        } else {
            "stopped"
        },
        input.kernel_version.as_deref().unwrap_or("unknown"),
        input.proxy_mode,
        input.mixed_port,
        input.takeover.proxy_observed,
        input.takeover.tun_observed,
        update_summary,
        input.syncable.profiles.len(),
        input.active_connections_count,
        input.closed_connections_count,
        input.rules_count,
        network_interfaces.len(),
        optimal_checks,
        connection_quality_checks.len(),
    );

    Ok(DiagnosticPreview {
        takeover: input.takeover,
        summary_text,
        connection_quality_checks,
        system_info_json,
        network_interfaces,
        redacted_settings_toml,
        redacted_local_toml,
        redacted_active_yaml,
        recent_logs_tail,
    })
}

/// Atomically writes a deflated diagnostic `.zip` bundle to `output_path`.
///
/// Always includes the latest sanitized `crash-*.log` (when present in `logs_dir`) as its own ZIP
/// entry in addition to `recent-logs.txt`, even when a newer `verve.log.*` exists after restart.
pub(crate) fn write_diagnostic_bundle_zip(
    preview: &DiagnosticPreview,
    latest_crash_log: Option<(&str, &str)>,
    output_path: &Path,
) -> Result<(), CoreError> {
    let mut cursor = Cursor::new(Vec::with_capacity(16 * 1024));
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let entries = [
            ("system-info.json", preview.system_info_json.as_bytes()),
            (
                "settings.redacted.toml",
                preview.redacted_settings_toml.as_bytes(),
            ),
            (
                "local.redacted.toml",
                preview.redacted_local_toml.as_bytes(),
            ),
            (
                "active.redacted.yaml",
                preview.redacted_active_yaml.as_bytes(),
            ),
            ("recent-logs.txt", preview.recent_logs_tail.as_bytes()),
        ];

        for (name, bytes) in entries {
            writer.start_file(name, options).map_err(|err| {
                CoreError::Diagnostics(format!("zip start `{name}` failed: {err}"))
            })?;
            writer.write_all(bytes).map_err(|err| {
                CoreError::Diagnostics(format!("zip write `{name}` failed: {err}"))
            })?;
        }

        if let Some((crash_name, crash_text)) = latest_crash_log {
            writer.start_file(crash_name, options).map_err(|err| {
                CoreError::Diagnostics(format!("zip start `{crash_name}` failed: {err}"))
            })?;
            writer.write_all(crash_text.as_bytes()).map_err(|err| {
                CoreError::Diagnostics(format!("zip write `{crash_name}` failed: {err}"))
            })?;
        }

        writer
            .finish()
            .map_err(|err| CoreError::Diagnostics(format!("zip finalize failed: {err}")))?;
    }

    let archive_bytes = cursor.into_inner();
    atomic_write_bytes(output_path, &archive_bytes)?;
    Ok(())
}

/// Reads and sanitizes the latest `crash-*.log` in `logs_dir`, if present.
pub(crate) fn read_sanitized_latest_crash_log(
    input: &DiagnosticBuildInput,
) -> Option<(String, String)> {
    let (file_name, raw) = read_latest_crash_log_tail(&input.logs_dir)?;
    if raw.trim().is_empty() {
        return None;
    }
    let raw_active_yaml = std::fs::read_to_string(input.runtime_dir.join("active.yaml")).ok();
    let secrets =
        collect_known_secrets_with_yaml(&input.syncable, &input.local, raw_active_yaml.as_deref());
    Some((file_name, sanitize_log_text(&raw, &secrets)))
}

/// Returns the monotonic severity rank of a [`LogLevel`] for `>=` threshold comparisons.
#[must_use]
pub const fn log_level_rank(level: LogLevel) -> u8 {
    match level {
        LogLevel::Debug => 0,
        LogLevel::Info => 1,
        LogLevel::Warning => 2,
        LogLevel::Error => 3,
        LogLevel::Silent => 4,
    }
}

/// Returns `true` when `entry` satisfies optional minimum severity threshold (`>= min_level`)
/// and optional case-insensitive substring `query` against `entry.payload`.
#[must_use]
pub fn log_entry_matches_filter(
    entry: &LogEntry,
    min_level: Option<LogLevel>,
    query: Option<&str>,
) -> bool {
    if let Some(min) = min_level
        && log_level_rank(entry.level) < log_level_rank(min)
    {
        return false;
    }
    let Some(needle) = query.map(str::trim).filter(|q| !q.is_empty()) else {
        return true;
    };
    if needle.is_ascii() {
        let needle_bytes = needle.as_bytes();
        entry
            .payload
            .as_bytes()
            .windows(needle_bytes.len())
            .any(|w| w.eq_ignore_ascii_case(needle_bytes))
    } else {
        entry
            .payload
            .to_lowercase()
            .contains(&needle.to_lowercase())
    }
}

/// Formats log entries matching optional `min_level` (`>=`) and substring `query` as
/// `[HH:MM:SS.mmm] [LEVEL] payload` lines, returning `(formatted_text, matched_line_count)`.
#[must_use]
pub fn format_filtered_logs_text(
    logs: &VecDeque<LogEntry>,
    min_level: Option<LogLevel>,
    query: Option<&str>,
) -> (String, usize) {
    let mut out = String::new();
    let mut count = 0usize;
    for entry in logs {
        if !log_entry_matches_filter(entry, min_level, query) {
            continue;
        }
        let time = format_utc_hms_millis(entry.timestamp_unix_ms);
        let level = match entry.level {
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warning => "WARN",
            LogLevel::Error => "ERROR",
            LogLevel::Silent => "SILENT",
        };
        out.push('[');
        out.push_str(&time);
        out.push_str("] [");
        out.push_str(level);
        out.push_str("] ");
        out.push_str(&entry.payload);
        out.push('\n');
        count += 1;
    }
    (out, count)
}

/// Formats log entries as `[HH:MM:SS.mmm] [LEVEL] payload` lines.
pub fn format_logs_text(logs: &VecDeque<LogEntry>) -> String {
    format_filtered_logs_text(logs, None, None).0
}

/// Atomically exports sanitized formatted log lines matching optional `min_level` and `query`
/// to `output_path` and returns the number of lines written.
pub(crate) fn write_logs_text_file_filtered(
    logs: &VecDeque<LogEntry>,
    min_level: Option<LogLevel>,
    query: Option<&str>,
    output_path: &Path,
    literal_secrets: &[String],
) -> Result<usize, CoreError> {
    let (text, count) = format_filtered_logs_text(logs, min_level, query);
    let sanitized = sanitize_log_text(&text, literal_secrets);
    atomic_write_str(output_path, &sanitized)?;
    Ok(count)
}

/// Scrubs credentials, bearer tokens, sensitive key/value pairs (including space-separated
/// `key: value` / `"password": "secret"` forms), URL tokens, and known literal secrets from
/// diagnostic log text.
pub fn sanitize_log_text(raw: &str, literal_secrets: &[String]) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        out.push_str(&sanitize_log_line(line, literal_secrets));
        out.push('\n');
    }
    out
}

fn sanitize_log_line(line: &str, literal_secrets: &[String]) -> String {
    let mut scrubbed = line.to_owned();

    for secret in literal_secrets {
        if !secret.is_empty() && scrubbed.contains(secret.as_str()) {
            scrubbed = scrubbed.replace(secret.as_str(), REDACTED_PLACEHOLDER);
        }
    }

    // Scrub `Bearer <token>` and `Basic <token>` authorization values (case-insensitive).
    scrubbed = redact_auth_scheme_tokens(&scrubbed, "bearer ");
    scrubbed = redact_auth_scheme_tokens(&scrubbed, "basic ");

    // Scrub whitespace-delimited tokens containing URLs, inline `key=value`/`key:value`, and
    // space-separated `key: value` / `"password": "secret"` pairs.
    let raw_tokens: Vec<&str> = scrubbed.split_whitespace().collect();
    let mut tokens: Vec<String> = Vec::with_capacity(raw_tokens.len());
    let mut i = 0usize;
    while i < raw_tokens.len() {
        let token = raw_tokens[i];
        if i + 1 < raw_tokens.len() && is_sensitive_key_prefix_token(token) {
            let next = raw_tokens[i + 1];
            // Preserve `Authorization: Bearer [REDACTED]` / `Basic [REDACTED]` already scrubbed above.
            let is_auth_scheme = (next.eq_ignore_ascii_case("bearer")
                || next.eq_ignore_ascii_case("basic"))
                && raw_tokens
                    .get(i + 2)
                    .is_some_and(|after| after.contains(REDACTED_PLACEHOLDER));
            if !is_auth_scheme {
                tokens.push(token.to_owned());
                tokens.push(redact_standalone_value_token(next));
                i += 2;
                continue;
            }
        }
        if token.contains("://") {
            tokens.push(sanitize_url_token(token));
        } else if let Some(redacted) = redact_sensitive_kv_token(token) {
            tokens.push(redacted);
        } else {
            tokens.push(token.to_owned());
        }
        i += 1;
    }

    tokens.join(" ")
}

fn is_sensitive_key_name(key_lower: &str) -> bool {
    matches!(
        key_lower,
        "secret"
            | "password"
            | "passwd"
            | "passphrase"
            | "token"
            | "uuid"
            | "psk"
            | "pre-shared-key"
            | "preshared-key"
            | "authorization"
            | "proxy-authorization"
            | "cookie"
            | "api-key"
            | "api_key"
            | "access_token"
            | "access-token"
            | "private_key"
            | "private-key"
            | "auth"
            | "authentication"
            | "protocol-param"
    ) || key_lower.contains("secret")
        || key_lower.contains("password")
        || key_lower.contains("passphrase")
        || key_lower.contains("token")
}

/// Returns `true` when `token` is a standalone sensitive key followed by `:` or `=` (such as
/// `"password":`, `secret:`, or `token=`) whose value resides in the next whitespace-delimited token.
fn is_sensitive_key_prefix_token(token: &str) -> bool {
    let Some(lhs) = token.strip_suffix(':').or_else(|| token.strip_suffix('=')) else {
        return false;
    };
    let key_lower = lhs
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    !key_lower.is_empty() && is_sensitive_key_name(&key_lower)
}

fn redact_standalone_value_token(val: &str) -> String {
    let leading_trim = val.trim_start_matches(['"', '\'', '(', '[', '{', '`']);
    let prefix_len = val.len() - leading_trim.len();
    let trimmed = leading_trim.trim_end_matches(['"', '\'', ',', ';', ')', ']', '}', '`']);
    let suffix_len = leading_trim.len() - trimmed.len();
    let prefix = &val[..prefix_len];
    let suffix = &val[val.len() - suffix_len..];
    if trimmed.is_empty() {
        return val.to_owned();
    }
    format!("{prefix}{REDACTED_PLACEHOLDER}{suffix}")
}

fn redact_auth_scheme_tokens(input: &str, scheme_prefix: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if !lower.contains(scheme_prefix) {
        return input.to_owned();
    }
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let bytes = input.as_bytes();
    while let Some(rel) = lower[cursor..].find(scheme_prefix) {
        let start = cursor + rel;
        let prefix_end = start + scheme_prefix.len();
        // Require a non-alphanumeric boundary before the auth scheme name.
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            result.push_str(&input[cursor..prefix_end]);
            cursor = prefix_end;
            continue;
        }
        let mut tok_start = prefix_end;
        while tok_start < bytes.len() && matches!(bytes[tok_start], b' ' | b'\t') {
            tok_start += 1;
        }
        result.push_str(&input[cursor..tok_start]);
        let mut tok_end = tok_start;
        while tok_end < bytes.len()
            && !bytes[tok_end].is_ascii_whitespace()
            && !matches!(bytes[tok_end], b',' | b';' | b'"' | b'\'' | b')' | b']')
        {
            tok_end += 1;
        }
        if tok_end > tok_start {
            result.push_str(REDACTED_PLACEHOLDER);
        }
        cursor = tok_end;
    }
    result.push_str(&input[cursor..]);
    result
}

fn sanitize_url_token(token: &str) -> String {
    let leading_trim = token.trim_start_matches(['"', '\'', '(', '[', '<', '`']);
    let prefix_len = token.len() - leading_trim.len();
    let trimmed = leading_trim.trim_end_matches(['"', '\'', ')', ']', '>', ',', ';', '`']);
    let suffix_len = leading_trim.len() - trimmed.len();
    let prefix = &token[..prefix_len];
    let suffix = &token[token.len() - suffix_len..];
    format!(
        "{prefix}{}{suffix}",
        sanitize_url_credentials_and_query(trimmed)
    )
}

fn redact_sensitive_kv_token(token: &str) -> Option<String> {
    let sep = if token.contains('=') { '=' } else { ':' };
    let (lhs, rhs) = token.split_once(sep)?;
    if rhs.trim_matches(['"', '\'', ',', ';']).is_empty() {
        return None;
    }
    let key_lower = lhs
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    if !is_sensitive_key_name(&key_lower) {
        return None;
    }

    let trailing = rhs
        .chars()
        .rev()
        .take_while(|c| matches!(c, ',' | ';' | ')' | ']' | '}'))
        .count();
    let suffix = &rhs[rhs.len() - trailing..];
    Some(format!("{lhs}{sep}{REDACTED_PLACEHOLDER}{suffix}"))
}

pub(crate) fn collect_known_secrets_for_export(
    syncable: &SyncableConfig,
    local: &LocalMachineConfig,
    runtime_dir: &Path,
) -> Vec<String> {
    let raw_active_yaml = std::fs::read_to_string(runtime_dir.join("active.yaml")).ok();
    collect_known_secrets_with_yaml(syncable, local, raw_active_yaml.as_deref())
}

fn collect_known_secrets_with_yaml(
    syncable: &SyncableConfig,
    local: &LocalMachineConfig,
    raw_active_yaml: Option<&str>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    let mut push_if_non_empty = |val: &str| {
        let trimmed = val.trim();
        if trimmed.len() >= 4 {
            secrets.push(trimmed.to_owned());
        }
    };

    push_if_non_empty(&syncable.external_controller.secret);
    push_if_non_empty(&local.webdav.username);
    push_if_non_empty(&local.webdav.password);
    push_if_non_empty(&local.webdav.backup_passphrase);
    push_if_non_empty(&local.webdav.url);
    for profile in &syncable.profiles {
        if let verve_config::ProfileSource::Remote { url, .. } = &profile.source {
            push_if_non_empty(url);
        }
    }
    if let Some(yaml) = raw_active_yaml {
        collect_active_yaml_secrets(yaml, &mut push_if_non_empty);
    }
    // Scrub longer literals first so substrings never partially match ahead of full URLs/secrets.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    secrets
}

fn collect_active_yaml_secrets(yaml: &str, push: &mut impl FnMut(&str)) {
    let Ok(root) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml) else {
        return;
    };
    if let Some(secret) = root.get("secret").and_then(serde_yaml_ng::Value::as_str) {
        push(secret);
    }
    if let Some(auth_list) = root
        .get("authentication")
        .and_then(serde_yaml_ng::Value::as_sequence)
    {
        for entry in auth_list.iter().filter_map(serde_yaml_ng::Value::as_str) {
            push(entry);
            if let Some((user, pass)) = entry.split_once(':') {
                push(user);
                push(pass);
            }
        }
    }
    if let Some(proxies) = root
        .get("proxies")
        .and_then(serde_yaml_ng::Value::as_sequence)
    {
        const PROXY_SECRET_KEYS: &[&str] = &[
            "password",
            "uuid",
            "private-key",
            "pre-shared-key",
            "preshared-key",
            "psk",
            "auth-str",
            "token",
            "protocol-param",
            "username",
        ];
        for proxy in proxies.iter().filter_map(serde_yaml_ng::Value::as_mapping) {
            for &key in PROXY_SECRET_KEYS {
                if let Some(val) = proxy
                    .get(serde_yaml_ng::Value::from(key))
                    .and_then(serde_yaml_ng::Value::as_str)
                {
                    push(val);
                }
            }
        }
    }
}

fn build_sanitized_logs_tail(
    in_memory_logs: &VecDeque<LogEntry>,
    logs_dir: &Path,
    literal_secrets: &[String],
) -> String {
    let candidates = default_service_log_candidates(logs_dir);
    build_sanitized_logs_tail_with_service_candidates(
        in_memory_logs,
        logs_dir,
        &candidates,
        literal_secrets,
    )
}

fn build_sanitized_logs_tail_with_service_candidates(
    in_memory_logs: &VecDeque<LogEntry>,
    logs_dir: &Path,
    service_log_candidates: &[PathBuf],
    literal_secrets: &[String],
) -> String {
    let mut sections = Vec::new();

    if !in_memory_logs.is_empty() {
        let formatted = format_logs_text(in_memory_logs);
        let sanitized = sanitize_log_text(&formatted, literal_secrets);
        sections.push(format!("=== In-Memory Kernel Logs ===\n{sanitized}"));
    }

    if let Some((file_name, disk_tail)) = read_latest_rotated_log_tail(logs_dir)
        && !disk_tail.trim().is_empty()
    {
        let sanitized = sanitize_log_text(&disk_tail, literal_secrets);
        sections.push(format!(
            "=== Application Log Tail ({file_name}) ===\n{sanitized}"
        ));
    }

    if let Some((crash_name, crash_tail)) = read_latest_crash_log_tail(logs_dir)
        && !crash_tail.trim().is_empty()
    {
        let sanitized = sanitize_log_text(&crash_tail, literal_secrets);
        sections.push(format!(
            "=== Latest Crash Report ({crash_name}) ===\n{sanitized}"
        ));
    }

    if let Some((file_name, service_tail)) = read_service_log_tail(service_log_candidates)
        && !service_tail.trim().is_empty()
    {
        let sanitized = sanitize_log_text(&service_tail, literal_secrets);
        sections.push(format!(
            "=== Service Log Tail ({file_name}) ===\n{sanitized}"
        ));
    }

    if sections.is_empty() {
        "No recent logs captured.\n".to_owned()
    } else {
        sections.join("\n")
    }
}

fn default_service_log_candidates(logs_dir: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![logs_dir.join("verve-service.log")];
    #[cfg(windows)]
    {
        let program_data = std::env::var_os("ProgramData")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        candidates.push(
            program_data
                .join("Verve")
                .join("logs")
                .join("verve-service.log"),
        );
    }
    #[cfg(unix)]
    {
        candidates.push(PathBuf::from("/var/log/verve-service.log"));
    }
    candidates.push(std::env::temp_dir().join("verve-service.log"));
    candidates
}

fn read_service_log_tail(candidates: &[PathBuf]) -> Option<(String, String)> {
    for path in candidates {
        if let Some(tail) = read_log_file_tail(path)
            && !tail.trim().is_empty()
        {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "verve-service.log".to_owned());
            return Some((name, tail));
        }
    }
    None
}

fn read_latest_rotated_log_tail(logs_dir: &Path) -> Option<(String, String)> {
    let entries = std::fs::read_dir(logs_dir).ok()?;
    let mut newest: Option<(SystemTime, PathBuf, String)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if file_name == "verve-service.log"
            || file_name == "verve-service.log.1"
            || is_crash_log_file_name(&file_name)
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if newest
            .as_ref()
            .is_none_or(|(best_t, _, _)| modified > *best_t)
        {
            newest = Some((modified, path, file_name));
        }
    }

    let (_, path, file_name) = newest?;
    let tail = read_log_file_tail(&path)?;
    Some((file_name, tail))
}

fn is_crash_log_file_name(file_name: &str) -> bool {
    file_name.starts_with("crash-") && file_name.ends_with(".log")
}

fn read_latest_crash_log_tail(logs_dir: &Path) -> Option<(String, String)> {
    let entries = std::fs::read_dir(logs_dir).ok()?;
    let mut newest: Option<(SystemTime, PathBuf, String)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if !is_crash_log_file_name(&file_name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if newest
            .as_ref()
            .is_none_or(|(best_t, _, _)| modified > *best_t)
        {
            newest = Some((modified, path, file_name));
        }
    }

    let (_, path, file_name) = newest?;
    let tail = read_log_file_tail(&path)?;
    Some((file_name, tail))
}

fn read_log_file_tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    let max_bytes = MAX_DISK_LOG_TAIL_BYTES as u64;
    let truncated_head = len > max_bytes;
    if truncated_head {
        let _ = file.seek(SeekFrom::Start(len - max_bytes));
    }
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if truncated_head && lines.len() > 1 {
        lines.remove(0);
    }
    let start = lines.len().saturating_sub(MAX_DISK_LOG_TAIL_LINES);
    Some(lines[start..].join("\n"))
}

fn format_utc_hms_millis(timestamp_unix_ms: u64) -> String {
    let total_secs = timestamp_unix_ms / 1_000;
    let millis = timestamp_unix_ms % 1_000;
    let secs_of_day = total_secs % 86_400;
    let hours = secs_of_day / 3_600;
    let minutes = (secs_of_day % 3_600) / 60;
    let seconds = secs_of_day % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_logs_text_uses_expected_hms_millis_format() {
        let mut logs = VecDeque::new();
        // 01:02:03.456 UTC
        let ts = (3600 + (2 * 60) + 3) * 1000 + 456;
        logs.push_back(LogEntry {
            level: LogLevel::Warning,
            payload: "proxy timeout".into(),
            timestamp_unix_ms: ts,
        });
        let text = format_logs_text(&logs);
        assert_eq!(text, "[01:02:03.456] [WARN] proxy timeout\n");
    }

    #[test]
    fn sanitize_log_text_scrubs_bearer_basic_urls_kv_and_known_secrets() {
        let raw = concat!(
            "2026-12-01 INFO GET https://user:pw123@sub.example.com/get?token=topsecret#frag\n",
            "2026-12-01 DEBUG Authorization: Bearer MySuperBearerToken999\n",
            "2026-12-01 DEBUG Authorization: Basic YWxpY2U6c2VjcmV0cGFzcw==\n",
            "2026-12-01 DEBUG Proxy-Authorization: basic dXNlcjpwYXNzMTIz\n",
            "2026-12-01 WARN WebDAV GET `https://davuser:davpw@dav.example.com/file?sig=1` failed\n",
            "2026-12-01 WARN failed with password=hidden_pass secret=ctrl_secret_888\n",
            "2026-12-01 ERROR echoed literal MyExactVaultPassphrase\n",
        );
        let scrubbed = sanitize_log_text(raw, &["MyExactVaultPassphrase".into()]);
        for forbidden in [
            "pw123",
            "topsecret",
            "frag",
            "MySuperBearerToken999",
            "YWxpY2U6c2VjcmV0cGFzcw==",
            "dXNlcjpwYXNzMTIz",
            "davuser",
            "davpw",
            "sig=1",
            "hidden_pass",
            "ctrl_secret_888",
            "MyExactVaultPassphrase",
        ] {
            assert!(
                !scrubbed.contains(forbidden),
                "scrubbed log leaked `{forbidden}`:\n{scrubbed}"
            );
        }
        assert!(scrubbed.contains(REDACTED_PLACEHOLDER));
        assert!(scrubbed.contains("sub.example.com/get"));
        assert!(scrubbed.contains("dav.example.com/file"));
    }

    #[test]
    fn diagnostics_includes_sanitized_service_log_tail_and_skips_when_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logs_dir = dir.path().join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::write(logs_dir.join("verve.log"), "2026-12-01 INFO app started\n").unwrap();

        let service_log = dir.path().join("verve-service.log");
        let in_mem = VecDeque::new();

        // 1. Absent service log is skipped cleanly.
        let without_service = build_sanitized_logs_tail_with_service_candidates(
            &in_mem,
            &logs_dir,
            std::slice::from_ref(&service_log),
            &[],
        );
        assert!(without_service.contains("Application Log Tail (verve.log)"));
        assert!(!without_service.contains("Service Log Tail"));

        // 2. Present service log is included and sanitized.
        std::fs::write(
            &service_log,
            concat!(
                "2026-12-01 INFO verve-service starting\n",
                "2026-12-01 ERROR auth header Basic YWxpY2U6c2VjcmV0\n",
                "2026-12-01 WARN endpoint https://svcuser:svcpw@example.com/dav?key=xyz\n",
            ),
        )
        .unwrap();
        let with_service = build_sanitized_logs_tail_with_service_candidates(
            &in_mem,
            &logs_dir,
            std::slice::from_ref(&service_log),
            &[],
        );
        assert!(with_service.contains("=== Service Log Tail (verve-service.log) ==="));
        assert!(with_service.contains("verve-service starting"));
        for forbidden in ["YWxpY2U6c2VjcmV0", "svcuser", "svcpw", "key=xyz"] {
            assert!(
                !with_service.contains(forbidden),
                "service log tail leaked `{forbidden}`:\n{with_service}"
            );
        }
        assert!(with_service.contains(REDACTED_PLACEHOLDER));
    }

    #[test]
    fn wave2_diagnostics_space_colon_redaction_active_yaml_secrets_and_crash_log_bundling() {
        // 1. Space-separated `key: value` and JSON `"password": "secret"` redaction
        let raw = concat!(
            "2026-12-14 INFO password: MyColonPassword\n",
            "2026-12-14 INFO {\"password\": \"JsonSecret42\", \"token\": \"Tok99\"}\n",
        );
        let scrubbed = sanitize_log_text(raw, &[]);
        for secret in ["MyColonPassword", "JsonSecret42", "Tok99"] {
            assert!(
                !scrubbed.contains(secret),
                "scrubbed log leaked `{secret}`:\n{scrubbed}"
            );
        }

        // 2. collect_known_secrets_with_yaml captures webdav.username and active YAML proxy creds
        let syncable = SyncableConfig::default();
        let mut local = LocalMachineConfig::default();
        local.webdav.username = "dav_alice_user".into();
        let active_yaml = "\
secret: ActiveCtrlSecret
authentication:
  - proxyuser:proxypass99
proxies:
  - name: hk
    type: vmess
    uuid: 99999999-aaaa-bbbb-cccc-dddddddddddd
    password: NodePassword88
    private-key: WgPrivKey77
";
        let secrets = collect_known_secrets_with_yaml(&syncable, &local, Some(active_yaml));
        for expected in [
            "dav_alice_user",
            "ActiveCtrlSecret",
            "proxyuser",
            "proxypass99",
            "99999999-aaaa-bbbb-cccc-dddddddddddd",
            "NodePassword88",
            "WgPrivKey77",
        ] {
            assert!(
                secrets.iter().any(|s| s == expected),
                "missing `{expected}` in {secrets:?}"
            );
        }

        // 3. Latest crash-*.log is ALWAYS included in both tail and ZIP even when verve.log is newer
        let dir = tempfile::tempdir().unwrap();
        let logs_dir = dir.path().join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::write(
            logs_dir.join("crash-2026-12-10.log"),
            "PANIC at main.rs:10 password=CrashSecret123\n",
        )
        .unwrap();
        // Write verve.log after crash log so verve.log has a strictly newer mtime.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(logs_dir.join("verve.log"), "2026-12-14 INFO healthy\n").unwrap();

        let in_mem = VecDeque::new();
        let tail = build_sanitized_logs_tail_with_service_candidates(&in_mem, &logs_dir, &[], &[]);
        assert!(tail.contains("=== Latest Crash Report (crash-2026-12-10.log) ==="));
        assert!(tail.contains("PANIC at main.rs:10"));
        assert!(!tail.contains("CrashSecret123"));

        let zip_path = dir.path().join("diag.zip");
        let preview = DiagnosticPreview {
            takeover: Default::default(),
            summary_text: "{}".into(),
            connection_quality_checks: Vec::new(),
            system_info_json: "{}".into(),
            network_interfaces: Vec::new(),
            redacted_settings_toml: String::new(),
            redacted_local_toml: String::new(),
            redacted_active_yaml: String::new(),
            recent_logs_tail: tail,
        };
        let latest_crash = read_latest_crash_log_tail(&logs_dir)
            .map(|(name, raw)| (name, sanitize_log_text(&raw, &[])));
        write_diagnostic_bundle_zip(
            &preview,
            latest_crash
                .as_ref()
                .map(|(name, body)| (name.as_str(), body.as_str())),
            &zip_path,
        )
        .unwrap();
        let file = std::fs::File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut crash_entry = archive
            .by_name("crash-2026-12-10.log")
            .expect("crash log must be bundled into diagnostic ZIP");
        let mut crash_body = String::new();
        std::io::Read::read_to_string(&mut crash_entry, &mut crash_body).unwrap();
        assert!(crash_body.contains("PANIC at main.rs:10"));
        assert!(!crash_body.contains("CrashSecret123"));
    }

    #[test]
    fn connection_quality_checks_flag_suboptimal_configs_and_pass_defaults() {
        let defaults = SyncableConfig::default();
        let ok_checks = evaluate_connection_quality_checks(&defaults, true, false);
        assert_eq!(ok_checks.len(), 5);
        assert!(
            ok_checks
                .iter()
                .all(|c| c.severity == ConnectionQualitySeverity::Ok),
            "default config with system proxy only must pass all 5 quality checks: {ok_checks:?}"
        );

        let tun_ok = evaluate_connection_quality_checks(&defaults, false, true);
        assert!(
            tun_ok
                .iter()
                .all(|c| c.severity == ConnectionQualitySeverity::Ok),
            "default mips TUN config without system proxy must pass all 5 quality checks"
        );

        let mut degraded = SyncableConfig::default();
        degraded.tun.stack = "gvisor".into();
        degraded.tun.strict_route = true;
        degraded.auto_close_connections = false;
        degraded.tcp_concurrent = false;
        degraded.dns.enabled = true;
        degraded.dns.respect_rules = true;
        degraded.dns.fallback = vec!["tls://8.8.4.4:853".into()];

        let warnings = evaluate_connection_quality_checks(&degraded, true, true);
        assert_eq!(warnings.len(), 5);
        assert!(
            warnings
                .iter()
                .all(|c| c.severity == ConnectionQualitySeverity::Warning),
            "all 5 checks must emit Warning when every suboptimal toggle is active: {warnings:?}"
        );
    }

    #[test]
    fn takeover_preserves_mismatches_without_raw_failure_details() {
        let settings = SyncableConfig {
            tun_enabled: true,
            ..Default::default()
        };
        let runtime = RuntimeSlice {
            system_proxy_enabled: true,
            tun_verifying: true,
            service_version: Some("0.8.0".into()),
            service_needs_repair: true,
            service_status: ServiceStatus::Unavailable {
                reason: Some("private detail".into()),
            },
            ..Default::default()
        };
        let state = TakeoverDiagnostics::capture(&settings, &runtime, true);
        assert!(state.proxy_observed && !state.proxy_requested);
        assert!(state.tun_requested && !state.tun_observed && state.tun_verifying);
        let report = serde_json::to_string(&state).unwrap();
        assert!(!report.contains("private detail"));
        let fault = state.fault.unwrap();
        assert_eq!(
            fault.primary_action,
            Some(crate::RecoveryAction::RepairService)
        );
        assert!(fault.detail.is_none());
    }

    #[test]
    fn diagnostics_records_install_mode_and_redacted_update_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime_dir = dir.path().join("runtime");
        let logs_dir = dir.path().join("logs");
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::create_dir_all(&logs_dir).unwrap();

        let installed_preview = build_diagnostic_preview(DiagnosticBuildInput {
            syncable: SyncableConfig::default(),
            local: LocalMachineConfig::default(),
            runtime_dir: runtime_dir.clone(),
            logs_dir: logs_dir.clone(),
            takeover: TakeoverDiagnostics {kernel_running:true,proxy_observed:true,..Default::default()},
            kernel_version: Some("Mihomo v1.19.35".into()),
            proxy_mode: ProxyMode::Rule,
            mixed_port: 7897,
            service_status: ServiceStatus::Unavailable{reason:Some("private service error".into())},
            active_profile_id: None,
            active_profile_name: None,
            has_control_endpoint: true,
            active_connections_count: 0,
            closed_connections_count: 0,
            rules_count: 0,
            logs: VecDeque::new(),
            install_mode: install_mode_label(false),
            update_state: UpdateRuntimeState {
                stage: UpdateStage::Failed {
                    message: "installer download request failed for https://alice:topsecret@updates.example.com/setup.exe?token=tok123: timed out".into(),
                },
                latest: None,
                last_checked_unix_secs: Some(1_700_000_000),
                triggered_automatically: false,
            },
            profile_fetch_diagnostics: BTreeMap::new(),
        })
        .expect("installed diagnostic preview");

        assert!(
            installed_preview.summary_text.contains("installed"),
            "summary must include installed mode: {}",
            installed_preview.summary_text
        );
        assert!(
            installed_preview.summary_text.contains("Update: failed"),
            "summary must include update stage: {}",
            installed_preview.summary_text
        );
        assert!(!installed_preview.summary_text.contains("topsecret"));
        assert!(!installed_preview.summary_text.contains("tok123"));
        assert!(
            !installed_preview
                .system_info_json
                .contains("private service error")
        );
        let exported: serde_json::Value =
            serde_json::from_str(&installed_preview.system_info_json).unwrap();
        assert_eq!(
            exported["runtime"]["takeover"],
            serde_json::to_value(&installed_preview.takeover).unwrap()
        );

        let installed_json: serde_json::Value =
            serde_json::from_str(&installed_preview.system_info_json).expect("valid json");
        assert_eq!(installed_json["install_mode"], "installed");
        assert_eq!(installed_json["update"]["stage"], "failed");
        let err_text = installed_json["update"]["last_error"]
            .as_str()
            .expect("redacted last_error");
        assert!(err_text.contains("https://updates.example.com/<redacted>"));
        assert!(!err_text.contains("topsecret"));
        assert!(!err_text.contains("tok123"));

        let portable_preview = build_diagnostic_preview(DiagnosticBuildInput {
            syncable: SyncableConfig::default(),
            local: LocalMachineConfig::default(),
            runtime_dir,
            logs_dir,
            takeover: TakeoverDiagnostics {
                kernel_running: false,
                proxy_observed: false,
                ..Default::default()
            },
            kernel_version: None,
            proxy_mode: ProxyMode::Rule,
            mixed_port: 7897,
            service_status: ServiceStatus::default(),
            active_profile_id: None,
            active_profile_name: None,
            has_control_endpoint: false,
            active_connections_count: 0,
            closed_connections_count: 0,
            rules_count: 0,
            logs: VecDeque::new(),
            install_mode: install_mode_label(true),
            update_state: UpdateRuntimeState {
                stage: UpdateStage::Available,
                latest: Some(crate::updater::UpdateCheckResult {
                    current_version: "0.7.0".into(),
                    latest_version: "0.8.0".into(),
                    has_update: true,
                    release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.8.0".into(),
                    release_notes: None,
                    published_at: None,
                    installer_asset: None,
                }),
                last_checked_unix_secs: Some(1_700_000_123),
                triggered_automatically: true,
            },
            profile_fetch_diagnostics: BTreeMap::new(),
        })
        .expect("portable diagnostic preview");

        assert!(
            portable_preview.summary_text.contains("portable"),
            "summary must include portable mode: {}",
            portable_preview.summary_text
        );
        let portable_json: serde_json::Value =
            serde_json::from_str(&portable_preview.system_info_json).expect("valid json");
        assert_eq!(portable_json["install_mode"], "portable");
        assert_eq!(portable_json["update"]["stage"], "available");
        assert_eq!(portable_json["update"]["latest_version"], "0.8.0");
        assert_eq!(portable_json["update"]["has_update"], true);
        assert!(portable_json["update"]["last_error"].is_null());
    }

    #[test]
    fn write_logs_text_file_filtered_applies_threshold_query_and_sanitization() {
        let mut logs = VecDeque::new();
        logs.push_back(LogEntry {
            level: LogLevel::Debug,
            payload: "debug github handshake".into(),
            timestamp_unix_ms: 1_000,
        });
        logs.push_back(LogEntry {
            level: LogLevel::Info,
            payload: "info github Bearer SecretToken99".into(),
            timestamp_unix_ms: 2_000,
        });
        logs.push_back(LogEntry {
            level: LogLevel::Warning,
            payload: "warn example timeout".into(),
            timestamp_unix_ms: 3_000,
        });
        logs.push_back(LogEntry {
            level: LogLevel::Warning,
            payload: "warn github Bearer SecretToken99".into(),
            timestamp_unix_ms: 4_000,
        });
        logs.push_back(LogEntry {
            level: LogLevel::Error,
            payload: "error GITHUB dial failed for SecretLiteral42".into(),
            timestamp_unix_ms: 5_000,
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("filtered.txt");
        let count = write_logs_text_file_filtered(
            &logs,
            Some(LogLevel::Warning),
            Some("github"),
            &path,
            &["SecretLiteral42".into()],
        )
        .unwrap();
        assert_eq!(count, 2);

        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body.lines().count(), 2);
        assert!(body.contains("[WARN] warn github Bearer <REDACTED>"));
        assert!(body.contains("[ERROR] error GITHUB dial failed for <REDACTED>"));
        assert!(!body.contains("SecretToken99"));
        assert!(!body.contains("SecretLiteral42"));
        assert!(!body.contains("debug github"));
        assert!(!body.contains("info github"));
        assert!(!body.contains("warn example"));
    }
}
