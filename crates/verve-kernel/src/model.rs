//! Kernel-agnostic proxy domain model types and errors.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;

use futures_util::Stream;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Global routing mode applied by the proxy kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Route traffic according to the configured rule set.
    #[default]
    Rule,
    /// Route all traffic through the global selector.
    Global,
    /// Bypass proxies and connect directly.
    Direct,
}

/// Local control-plane IPC endpoint exposed by a proxy kernel process.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ControlEndpoint {
    /// Windows Named Pipe path (for example `\\.\pipe\verve-mihomo-default`).
    NamedPipe(String),
    /// Unix Domain Socket filesystem path.
    UnixSocket(PathBuf),
}

impl ControlEndpoint {
    /// Returns the platform-appropriate default control endpoint for a session tag.
    pub fn default_for_session(tag: &str) -> Self {
        let sanitized: String = tag
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let slug = if sanitized.is_empty() {
            "default"
        } else {
            sanitized.as_str()
        };

        #[cfg(windows)]
        {
            Self::NamedPipe(format!(r"\\.\pipe\verve-mihomo-{slug}"))
        }

        #[cfg(not(windows))]
        {
            Self::UnixSocket(std::env::temp_dir().join(format!("verve-mihomo-{slug}.sock")))
        }
    }

    /// Returns a string representation suitable for IPC transport arguments.
    pub fn as_str_lossy(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::NamedPipe(pipe) => std::borrow::Cow::Borrowed(pipe.as_str()),
            Self::UnixSocket(path) => path.to_string_lossy(),
        }
    }
}

/// Capabilities supported by a [`crate::ProxyKernel`] implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KernelCapabilities {
    /// Whether the kernel supports TUN interface capture.
    pub supports_tun: bool,
    /// Whether the kernel exposes live traffic rate telemetry.
    pub supports_traffic_stream: bool,
    /// Whether the kernel exposes live memory usage telemetry.
    pub supports_memory_stream: bool,
    /// Whether the kernel exposes live active connection snapshots.
    pub supports_connections_stream: bool,
    /// Whether the kernel exposes live structured log streaming.
    pub supports_logs_stream: bool,
    /// Whether the kernel supports node latency testing.
    pub supports_delay_test: bool,
    /// Whether the kernel supports external proxy/rule providers.
    pub supports_providers: bool,
}

/// Complete proxy group and node topology fetched from the kernel.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProxyTopology {
    /// Ordered proxy groups exposed to the user.
    pub groups: Vec<ProxyGroup>,
    /// All known proxy nodes indexed by unique node name.
    pub nodes: BTreeMap<String, ProxyNode>,
}

/// A selectable or automatic proxy group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyGroup {
    /// Display name of the proxy group.
    pub name: String,
    /// Group selection/failover strategy.
    pub kind: ProxyGroupKind,
    /// Currently active member proxy or sub-group name, if known.
    pub now: Option<String>,
    /// Manually pinned member proxy name on automated groups (`URLTest`/`Fallback`/`LoadBalance`), if any.
    #[serde(default)]
    pub fixed: Option<String>,
    /// Ordered list of member proxy or sub-group names.
    pub all: Vec<String>,
    /// Whether the group should be hidden from primary UI selectors.
    pub hidden: bool,
    /// Latency test URL configured on the group, or `None` when the group uses the default.
    #[serde(default)]
    pub test_url: Option<String>,
}

impl ProxyGroup {
    /// Returns the URL latency tests of this group should use: its own [`Self::test_url`], or
    /// `default_url` when the group has none.
    pub fn effective_test_url<'a>(&'a self, default_url: &'a str) -> &'a str {
        self.test_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .unwrap_or(default_url)
    }
}

/// Strategy kind of a [`ProxyGroup`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProxyGroupKind {
    /// Manual selector group.
    Select,
    /// Lowest-latency automated selector.
    UrlTest,
    /// Ordered availability fallback selector.
    Fallback,
    /// Load-balancing group across healthy nodes.
    LoadBalance,
    /// Chained proxy relay group.
    Relay,
    /// Smart adaptive automated selector group.
    Smart,
    /// Built-in direct outbound.
    Direct,
    /// Built-in reject/drop outbound.
    Reject,
    /// Unrecognized upstream group kind preserved verbatim.
    Unknown(String),
}

/// Four-state latency probe outcome for an outbound proxy node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProxyDelayState {
    /// Node has not been probed yet (or its cached result was cleared on restart).
    #[default]
    Untested,
    /// Node responded with a valid round-trip latency in milliseconds (`>= 1`).
    Measured {
        /// Measured round-trip delay in milliseconds.
        delay_ms: u16,
    },
    /// The most recent latency probe timed out.
    Timeout,
    /// The most recent latency probe failed with a non-timeout error.
    Error,
}

impl ProxyDelayState {
    /// Returns the measured latency in milliseconds when [`Self::Measured`], or `None`.
    pub const fn measured_ms(self) -> Option<u16> {
        match self {
            Self::Measured { delay_ms } => Some(delay_ms),
            Self::Untested | Self::Timeout | Self::Error => None,
        }
    }

    /// Returns `true` when this state holds a valid measured latency.
    pub const fn is_measured(self) -> bool {
        matches!(self, Self::Measured { .. })
    }
}

/// An individual outbound proxy node or built-in outbound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyNode {
    /// Unique node name.
    pub name: String,
    /// Normalized protocol label (for example `"vless"`, `"trojan"`, `"ss"`).
    pub protocol: String,
    /// Whether UDP relay is enabled for this node.
    pub udp: bool,
    /// Most recent measured round-trip delay in milliseconds, if available.
    pub latest_delay_ms: Option<u16>,
    /// Structured four-state outcome of the most recent latency probe.
    #[serde(default)]
    pub delay_state: ProxyDelayState,
    /// Unix timestamp in seconds of the most recent latency probe or cached delay, if known.
    #[serde(default)]
    pub delay_tested_at_unix_secs: Option<i64>,
    /// Optional upstream relay proxy or group (`dialer-proxy`) configured for this node.
    #[serde(default)]
    pub dialer_proxy: Option<String>,
    /// Whether the node is currently considered reachable/alive.
    pub alive: bool,
}

impl ProxyNode {
    /// Returns the effective [`ProxyDelayState`], falling back to `latest_delay_ms` when
    /// `delay_state` was left at its default `Untested` (e.g., deserialized from legacy JSON
    /// or constructed with only `latest_delay_ms`).
    pub const fn effective_delay_state(&self) -> ProxyDelayState {
        match (self.delay_state, self.latest_delay_ms) {
            (ProxyDelayState::Untested, Some(delay_ms)) => ProxyDelayState::Measured { delay_ms },
            (state, _) => state,
        }
    }

    /// Updates `delay_state`, keeps `latest_delay_ms` synchronized, and records `tested_at_unix_secs`.
    pub fn set_delay_state(&mut self, state: ProxyDelayState, tested_at_unix_secs: Option<i64>) {
        self.delay_state = state;
        self.latest_delay_ms = state.measured_ms();
        if tested_at_unix_secs.is_some() || matches!(state, ProxyDelayState::Untested) {
            self.delay_tested_at_unix_secs = tested_at_unix_secs;
        }
    }
}

/// Kind of external kernel provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    /// External proxy node subscription provider.
    Proxy,
    /// External routing rule set provider.
    Rule,
}

/// Metadata summary for an external proxy provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyProviderInfo {
    /// Unique provider name.
    pub name: String,
    /// Transport vehicle type (for example `"HTTP"`, `"File"`).
    pub vehicle_type: String,
    /// Node names currently supplied by this provider.
    pub proxies: Vec<String>,
    /// Last update timestamp string reported by the kernel, if available.
    pub updated_at: Option<String>,
    /// Uploaded bytes reported in provider subscription metadata, if available.
    #[serde(default)]
    pub subscription_upload: Option<u64>,
    /// Downloaded bytes reported in provider subscription metadata, if available.
    #[serde(default)]
    pub subscription_download: Option<u64>,
    /// Total traffic quota in bytes reported in provider subscription metadata, if available.
    #[serde(default)]
    pub subscription_total: Option<u64>,
    /// Subscription expiration Unix timestamp in seconds, if available.
    #[serde(default)]
    pub subscription_expire: Option<i64>,
}

/// Metadata summary for an external rule provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleProviderInfo {
    /// Unique rule provider name.
    pub name: String,
    /// Matching behavior (for example `"domain"`, `"ipcidr"`, `"classical"`).
    pub behavior: String,
    /// Transport vehicle type (for example `"HTTP"`, `"File"`).
    pub vehicle_type: String,
    /// Number of compiled rules contained in this provider.
    pub rule_count: usize,
    /// Last update timestamp string reported by the kernel, if available.
    pub updated_at: Option<String>,
}

/// A single active routing rule entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleEntry {
    /// Rule matcher type (for example `"DOMAIN-SUFFIX"`, `"GEOIP"`, `"MATCH"`).
    pub kind: String,
    /// Rule match expression or payload.
    pub payload: String,
    /// Target proxy or group name.
    pub proxy: String,
}

/// Snapshot of active routing rules and external rule providers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuleSnapshot {
    /// Ordered routing rules currently loaded in the kernel.
    pub rules: Vec<RuleEntry>,
    /// External rule providers registered in the kernel.
    pub providers: Vec<RuleProviderInfo>,
}

/// An active or recently observed network connection tracked by the kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    /// Unique connection identifier assigned by the kernel.
    pub id: String,
    /// Target domain host or fallback address.
    pub host: String,
    /// Resolved destination IP address, if known.
    pub destination_ip: Option<String>,
    /// Destination port number, if known.
    pub destination_port: Option<u16>,
    /// Source client IP address, if reported.
    #[serde(default)]
    pub source_ip: String,
    /// Source client port string, if reported.
    #[serde(default)]
    pub source_port: String,
    /// Originating OS process name, if reported.
    #[serde(default)]
    pub process: String,
    /// Originating OS process executable path, if reported.
    #[serde(default)]
    pub process_path: String,
    /// Sniffed TLS/HTTP destination host, if reported.
    #[serde(default)]
    pub sniff_host: String,
    /// Transport network (`"tcp"` / `"udp"`).
    pub network: String,
    /// Inbound listener or connection type label.
    pub conn_type: String,
    /// Matched rule type.
    pub rule: String,
    /// Matched rule payload.
    pub rule_payload: String,
    /// Resolution chain from outbound group down to leaf node.
    pub chains: Vec<String>,
    /// Cumulative uploaded bytes for this connection.
    pub upload_bytes: u64,
    /// Cumulative downloaded bytes for this connection.
    pub download_bytes: u64,
    /// Computed instantaneous uplink throughput in bytes per second.
    #[serde(default)]
    pub upload_bps: u64,
    /// Computed instantaneous downlink throughput in bytes per second.
    #[serde(default)]
    pub download_bps: u64,
    /// Connection start time in Unix epoch milliseconds.
    pub start_unix_ms: u64,
}

/// A previously active connection recorded after disappearing from live snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedConnectionInfo {
    /// Final observed metadata and cumulative counters for the connection (rates zeroed).
    pub info: ConnectionInfo,
    /// Timestamp when the connection was observed as closed, in Unix epoch milliseconds.
    pub closed_unix_ms: u64,
}

/// Point-in-time aggregate upload/download throughput sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrafficSample {
    /// Current uplink throughput in bytes per second.
    pub up_bps: u64,
    /// Current downlink throughput in bytes per second.
    pub down_bps: u64,
}

/// Point-in-time kernel memory footprint sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemorySample {
    /// Resident or in-use kernel memory in bytes.
    pub inuse_bytes: u64,
}

/// Severity level for kernel log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Verbose debugging trace.
    Debug,
    /// Informational lifecycle message.
    Info,
    /// Recoverable warning condition.
    Warning,
    /// Operational or connection error.
    Error,
    /// Suppress all kernel log output.
    Silent,
}

/// Live runtime configuration snapshot read back from the running proxy kernel
/// (for example Mihomo's `GET /configs`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KernelConfigReadback {
    /// Whether the kernel actually has its TUN device up (`tun.enable`).
    #[serde(default)]
    pub tun_enabled: bool,
    /// Active global routing mode reported by the kernel, if present.
    #[serde(default)]
    pub mode: Option<ProxyMode>,
    /// Active mixed HTTP/SOCKS listener port reported by the kernel, if enabled.
    #[serde(default)]
    pub mixed_port: Option<u16>,
    /// Whether LAN connections to local listeners are permitted, if reported.
    #[serde(default)]
    pub allow_lan: Option<bool>,
    /// Whether IPv6 support is enabled in the running kernel, if reported.
    #[serde(default)]
    pub ipv6: Option<bool>,
}

/// Structured log event emitted by the proxy kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Severity level of the log line.
    pub level: LogLevel,
    /// Formatted log payload text.
    pub payload: String,
    /// Event timestamp in Unix epoch milliseconds.
    pub timestamp_unix_ms: u64,
}

/// Telemetry stream channels supported by [`crate::ProxyKernel::open_telemetry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TelemetryKind {
    /// Live upload/download rate samples.
    Traffic,
    /// Live kernel memory usage samples.
    Memory,
    /// Live active connection snapshots.
    Connections,
    /// Live kernel log stream.
    Logs,
}

/// Unified telemetry event yielded by [`TelemetryStream`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TelemetryEvent {
    /// Uplink/downlink rate sample.
    Traffic(TrafficSample),
    /// Memory footprint sample.
    Memory(MemorySample),
    /// Active connections snapshot with cumulative totals.
    Connections {
        /// Cumulative uploaded bytes across tracked connections.
        upload_total: u64,
        /// Cumulative downloaded bytes across tracked connections.
        download_total: u64,
        /// Active connection records.
        connections: Vec<ConnectionInfo>,
    },
    /// Kernel log entry.
    Log(LogEntry),
}

/// Boxed asynchronous stream of [`TelemetryEvent`] updates.
pub type TelemetryStream = Pin<Box<dyn Stream<Item = Result<TelemetryEvent, KernelError>> + Send>>;

/// Diagnostic reported when kernel configuration preflight validation fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDiagnostic {
    /// 1-based line number in the validated config file, if reported.
    pub line: Option<usize>,
    /// 1-based column number in the validated config file, if reported.
    pub column: Option<usize>,
    /// Human-readable validation diagnostic message.
    pub message: String,
}

/// A single DNS resource record returned by [`crate::ProxyKernel::query_dns`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsAnswer {
    /// Owner domain name of the resource record (for example `"example.com."`).
    pub name: String,
    /// DNS resource record type code (for example `1` for `A`, `28` for `AAAA`, `5` for `CNAME`).
    pub record_type: u16,
    /// Time-to-live in seconds.
    pub ttl: u32,
    /// Record payload string (for example an IP address or CNAME target).
    pub data: String,
}

impl DnsAnswer {
    /// Returns a standard mnemonic for well-known DNS RR type codes, or `"TYPE<n>"`.
    pub fn record_type_label(&self) -> std::borrow::Cow<'static, str> {
        match self.record_type {
            1 => std::borrow::Cow::Borrowed("A"),
            2 => std::borrow::Cow::Borrowed("NS"),
            5 => std::borrow::Cow::Borrowed("CNAME"),
            6 => std::borrow::Cow::Borrowed("SOA"),
            12 => std::borrow::Cow::Borrowed("PTR"),
            15 => std::borrow::Cow::Borrowed("MX"),
            16 => std::borrow::Cow::Borrowed("TXT"),
            28 => std::borrow::Cow::Borrowed("AAAA"),
            33 => std::borrow::Cow::Borrowed("SRV"),
            64 => std::borrow::Cow::Borrowed("SVCB"),
            65 => std::borrow::Cow::Borrowed("HTTPS"),
            code => std::borrow::Cow::Owned(format!("TYPE{code}")),
        }
    }
}

/// Structured DNS lookup response returned by [`crate::ProxyKernel::query_dns`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DnsQueryResult {
    /// DNS response code (`0` = `NOERROR`, `2` = `SERVFAIL`, `3` = `NXDOMAIN`, etc.).
    pub status: u32,
    /// Answer resource records returned by the resolver.
    #[serde(default)]
    pub answers: Vec<DnsAnswer>,
    /// Optional resolver comment or diagnostic note.
    #[serde(default)]
    pub comment: Option<String>,
}

impl DnsQueryResult {
    /// Returns the standard DNS RCODE name for [`Self::status`].
    pub fn status_label(&self) -> std::borrow::Cow<'static, str> {
        match self.status {
            0 => std::borrow::Cow::Borrowed("NOERROR"),
            1 => std::borrow::Cow::Borrowed("FORMERR"),
            2 => std::borrow::Cow::Borrowed("SERVFAIL"),
            3 => std::borrow::Cow::Borrowed("NXDOMAIN"),
            4 => std::borrow::Cow::Borrowed("NOTIMP"),
            5 => std::borrow::Cow::Borrowed("REFUSED"),
            code => std::borrow::Cow::Owned(format!("RCODE {code}")),
        }
    }
}

/// Structured machine-readable classification of `verve-service` IPC / protocol errors.
///
/// Carried directly by [`KernelError::ServiceIpc`] and published in `RuntimeSlice::service_error_kind`
/// so core orchestration and desktop UI can distinguish transient unavailability from actionable
/// repair/reinstall conditions without string parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceErrorKind {
    /// Client and service protocol/app versions are incompatible (requires service reinstall/upgrade).
    UnsupportedVersion,
    /// OS-level peer authentication failed (requires service repair/reinstall).
    Unauthorized,
    /// Request arguments or staged runtime assets failed service validation.
    InvalidArgument,
    /// Mihomo binary path/hash failed service allowlist policy (requires service reinstall).
    UntrustedBinary,
    /// A supervised kernel process is already active.
    AlreadyRunning,
    /// No supervised kernel process is currently running.
    NotRunning,
    /// Service failed to spawn or stabilize the Mihomo kernel process.
    SpawnFailed,
    /// Unexpected internal error inside `verve-service`.
    Internal,
    /// IPC connect, write, or response read timed out.
    Timeout,
    /// Service daemon is not installed, stopped, or unreachable on its IPC endpoint.
    Unreachable,
}

impl ServiceErrorKind {
    /// Returns `true` when this error strongly indicates the user should run Service Repair / Reinstall.
    pub const fn needs_service_repair(self) -> bool {
        matches!(
            self,
            Self::UnsupportedVersion | Self::UntrustedBinary | Self::Unauthorized
        )
    }

    /// Recovers the structured [`ServiceErrorKind`] from a [`KernelError`] returned by [`crate::ServiceIpcClient`].
    pub fn from_kernel_error(err: &KernelError) -> Self {
        match err {
            KernelError::ServiceIpc { kind, .. } => *kind,
            KernelError::Timeout => Self::Timeout,
            KernelError::NotRunning => Self::NotRunning,
            KernelError::AlreadyRunning { .. } => Self::AlreadyRunning,
            KernelError::Io(io_err) if io_err.kind() == std::io::ErrorKind::PermissionDenied => {
                Self::Unauthorized
            }
            KernelError::ServiceUnavailable | KernelError::Io(_) => Self::Unreachable,
            KernelError::Protocol(msg) => Self::parse_protocol_message(msg),
            _ => Self::Internal,
        }
    }

    /// Best-effort parser for legacy mock or unstructured [`KernelError::Protocol`] strings.
    pub fn parse_protocol_message(msg: &str) -> Self {
        let trimmed = msg.trim();
        for (variant, tag, kind) in [
            (
                "UnsupportedVersion:",
                "[code=unsupported_version]",
                Self::UnsupportedVersion,
            ),
            ("Unauthorized:", "[code=unauthorized]", Self::Unauthorized),
            (
                "InvalidArgument:",
                "[code=invalid_argument]",
                Self::InvalidArgument,
            ),
            (
                "UntrustedBinary:",
                "[code=untrusted_binary]",
                Self::UntrustedBinary,
            ),
            (
                "AlreadyRunning:",
                "[code=already_running]",
                Self::AlreadyRunning,
            ),
            ("NotRunning:", "[code=not_running]", Self::NotRunning),
            ("SpawnFailed:", "[code=spawn_failed]", Self::SpawnFailed),
            ("Internal:", "[code=internal]", Self::Internal),
        ] {
            if trimmed.starts_with(variant) || trimmed.starts_with(tag) || trimmed.contains(tag) {
                return kind;
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("protocol version mismatch") || lower.contains("unsupported protocol") {
            Self::UnsupportedVersion
        } else if lower.contains("untrusted") || lower.contains("allowlist") {
            Self::UntrustedBinary
        } else if lower.contains("unauthorized") || lower.contains("permission denied") {
            Self::Unauthorized
        } else if lower.contains("already running") {
            Self::AlreadyRunning
        } else if lower.contains("not running") {
            Self::NotRunning
        } else if lower.contains("spawn") {
            Self::SpawnFailed
        } else if lower.contains("timed out") || lower.contains("timeout") {
            Self::Timeout
        } else {
            Self::Internal
        }
    }
}

/// Errors produced by kernel supervision and control-plane operations.
#[derive(Debug, Error)]
pub enum KernelError {
    /// Spawning the kernel child process failed.
    #[error("failed to spawn kernel process: {0}")]
    ProcessSpawn(#[source] std::io::Error),
    /// A supervised kernel process is already active.
    #[error("kernel process is already running (pid {pid})")]
    AlreadyRunning {
        /// Process ID of the already-running kernel.
        pid: u32,
    },
    /// Operation requires an active kernel process, but none is running.
    #[error("kernel process is not running")]
    NotRunning,
    /// Privileged `verve-service` supervision backend is unavailable in this build.
    #[error("privileged service supervisor is not available")]
    ServiceUnavailable,
    /// Structured error returned by the privileged `verve-service` IPC daemon.
    #[error("{kind:?}: {message}")]
    ServiceIpc {
        /// Machine-readable service IPC error classification.
        kind: ServiceErrorKind,
        /// Human-readable diagnostic message from the service or peer verification.
        message: String,
    },
    /// Control-plane endpoint configuration or connection error.
    #[error("kernel control endpoint error: {0}")]
    ControlEndpoint(String),
    /// Kernel control-plane request or response failed protocol semantics.
    #[error("kernel protocol error: {0}")]
    Protocol(String),
    /// Operation exceeded the configured timeout.
    #[error("kernel operation timed out")]
    Timeout,
    /// Kernel configuration preflight check failed with diagnostics.
    #[error("kernel configuration validation failed with {} diagnostic(s)", .0.len())]
    ValidationFailed(Vec<ConfigDiagnostic>),
    /// Generic I/O error.
    #[error("kernel I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The kernel adapter does not implement the requested optional operation.
    #[error("kernel operation is not supported: {0}")]
    Unsupported(&'static str),
}
