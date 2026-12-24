use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use verve_kernel::{ControlEndpoint, LogLevel, ProxyMode};

use crate::IgnoredFieldChange;

/// Structured diagnostic emitted when YAML parsing, merging, scripting,
/// runtime injection, or kernel preflight fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileDiagnostic {
    /// Pipeline stage where the failure occurred.
    pub stage: String,
    /// 1-based line number in the offending YAML/script source, if available.
    pub line: Option<usize>,
    /// 1-based column number in the offending YAML/script source, if available.
    pub column: Option<usize>,
    /// Human-readable error message.
    pub message: String,
}

impl fmt::Display for CompileDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(column)) => {
                write!(
                    f,
                    "[{}] line {}, column {}: {}",
                    self.stage, line, column, self.message
                )
            }
            (Some(line), None) => write!(f, "[{}] line {}: {}", self.stage, line, self.message),
            _ => write!(f, "[{}] {}", self.stage, self.message),
        }
    }
}

impl std::error::Error for CompileDiagnostic {}

/// Severity attached to a [`StageLog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StageLogLevel {
    /// Informational stage progress or script `console.*` output.
    #[default]
    Info,
    /// The compiler repaired or ignored something the user should know about
    /// (normalization fixes, ignored changes to app-controlled fields, unmatched deletes).
    Warning,
    /// An override failed and was skipped; the rest of the pipeline still ran.
    Error,
}

/// Structured informational log emitted by a [`crate::CompilerStage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageLog {
    /// Name of the emitting stage.
    pub stage: String,
    /// Log message content.
    pub message: String,
    /// Severity of this entry (defaults to [`StageLogLevel::Info`] for older payloads).
    #[serde(default)]
    pub level: StageLogLevel,
}

impl StageLog {
    /// Creates an [`StageLogLevel::Info`] entry for `stage`.
    pub fn info(stage: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            message: message.into(),
            level: StageLogLevel::Info,
        }
    }

    /// Creates a [`StageLogLevel::Warning`] entry for `stage`.
    pub fn warning(stage: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            message: message.into(),
            level: StageLogLevel::Warning,
        }
    }

    /// Creates a [`StageLogLevel::Error`] entry for `stage`.
    pub fn error(stage: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            stage: stage.into(),
            message: message.into(),
            level: StageLogLevel::Error,
        }
    }
}

/// Complete report from an in-memory dry-run [`crate::CompilerPipeline::compile_report`] execution.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompileReport {
    /// Final rendered YAML if no fatal diagnostics were emitted.
    pub yaml: Option<String>,
    /// Fatal diagnostics (profile parse, runtime injection, serialization); `yaml` is `None`
    /// whenever this is non-empty.
    pub diagnostics: Vec<CompileDiagnostic>,
    /// Diagnostics of override stages (Merge / Script) that failed and were skipped. The
    /// rest of the pipeline still ran, so `yaml` is still produced.
    #[serde(default)]
    pub skipped: Vec<CompileDiagnostic>,
    /// Stage and JS console logs captured before and during compilation (preserved even on failure).
    pub logs: Vec<StageLog>,
    /// Structured app-controlled field edits attempted by override stages that runtime injection
    /// will overwrite.
    #[serde(default)]
    pub ignored_changes: Vec<IgnoredFieldChange>,
}

/// Authoritative TUN interface settings injected by [`crate::RuntimeInjectionStage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunInjectionConfig {
    /// Network stack (`"mips"`, `"system"`, `"gvisor"`, or `"mixed"`).
    pub stack: String,
    /// Whether automatic route configuration is enabled (`auto-route`).
    pub auto_route: bool,
    /// Whether strict route enforcement is enabled (`strict-route`).
    pub strict_route: bool,
    /// DNS hijack patterns (`dns-hijack`).
    pub dns_hijack: Vec<String>,
    /// Virtual interface MTU (`mtu`).
    pub mtu: u16,
    /// Excluded CIDR address ranges (`route-exclude-address`).
    pub route_exclude_address: Vec<String>,
    /// Optional custom TUN device name (`device`).
    pub interface_name: Option<String>,
    /// Network interface names excluded from TUN auto-routing (`exclude-interface`).
    pub exclude_interface: Vec<String>,
    /// Network interface names explicitly included in TUN routing (`include-interface`).
    pub include_interface: Vec<String>,
    /// Optional override for Mihomo `auto-detect-interface` (`None` defaults to `true`).
    pub auto_detect_interface: Option<bool>,
}

impl Default for TunInjectionConfig {
    fn default() -> Self {
        let defaults = verve_config::TunConfig::default();
        Self {
            stack: defaults.stack,
            auto_route: defaults.auto_route,
            strict_route: defaults.strict_route,
            dns_hijack: defaults.dns_hijack,
            mtu: defaults.mtu,
            route_exclude_address: defaults.route_exclude_address,
            interface_name: None,
            exclude_interface: defaults.exclude_interface,
            include_interface: defaults.include_interface,
            auto_detect_interface: defaults.auto_detect_interface,
        }
    }
}

impl TunInjectionConfig {
    /// Returns the effective `auto-detect-interface` boolean (`true` when `None`).
    pub const fn effective_auto_detect_interface(&self) -> bool {
        match self.auto_detect_interface {
            Some(value) => value,
            None => true,
        }
    }
}

const fn default_true() -> bool {
    true
}

fn default_find_process_mode() -> String {
    verve_config::DEFAULT_FIND_PROCESS_MODE.to_owned()
}

/// Runtime network and control-plane settings injected by [`crate::RuntimeInjectionStage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInjectionConfig {
    /// Combined HTTP/SOCKS5 inbound port (`mixed-port`).
    pub mixed_port: u16,
    /// Whether LAN clients are permitted (`allow-lan`).
    pub allow_lan: bool,
    /// Whether IPv6 is enabled (`ipv6`).
    pub ipv6: bool,
    /// Global proxy routing mode (`mode`).
    pub mode: ProxyMode,
    /// Kernel log verbosity (`log-level`).
    pub log_level: LogLevel,
    /// Local control-plane IPC endpoint (`external-controller-pipe` or `external-controller-unix`).
    pub control_endpoint: ControlEndpoint,
    /// Whether TUN capture is enabled.
    pub tun_enabled: bool,
    /// Detailed TUN settings injected when `tun_enabled` is `true`.
    #[serde(default)]
    pub tun: TunInjectionConfig,
    /// Whether Mihomo unified delay measurement (`unified-delay`) is enabled.
    #[serde(default)]
    pub unified_delay: bool,
    /// Whether Mihomo concurrent TCP dialing (`tcp-concurrent`) is enabled.
    #[serde(default = "default_true")]
    pub tcp_concurrent: bool,
    /// Three-state domain sniffer policy (`auto`, `on`, or `off`).
    ///
    /// When `None`, [`Self::effective_sniffer_mode`] derives `On` if `dns.sniffer_enabled` is
    /// `true` and `Auto` otherwise.
    #[serde(default)]
    pub sniffer_mode: Option<verve_config::SnifferMode>,
    /// Mihomo `find-process-mode` (`"strict"` by default, `"always"`, or `"off"`).
    #[serde(default = "default_find_process_mode")]
    pub find_process_mode: String,
    /// Optional DNS override configuration (curated form or raw YAML dual-mode).
    #[serde(default)]
    pub dns: verve_config::DnsConfig,
    /// Opt-in Mihomo external TCP controller configuration (disabled by default).
    #[serde(default)]
    pub external_controller: verve_config::ExternalControllerConfig,
}

impl RuntimeInjectionConfig {
    /// Returns the effective domain sniffer policy (`sniffer_mode`, falling back to
    /// `dns.sniffer_enabled`: `true => On`, `false => Auto`).
    #[must_use]
    pub const fn effective_sniffer_mode(&self) -> verve_config::SnifferMode {
        match self.sniffer_mode {
            Some(mode) => mode,
            None if self.dns.sniffer_enabled => verve_config::SnifferMode::On,
            None => verve_config::SnifferMode::Auto,
        }
    }
}

/// Immutable inputs consumed across all stages of [`crate::CompilerPipeline`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileContext {
    /// Device authorization checked against the source before any user-authored override.
    #[serde(default)]
    pub inbound_policy: crate::InboundPolicy,
    /// Display name of the profile being compiled (passed to `ScriptEngine`).
    pub profile_name: String,
    /// Optional per-profile declarative Merge YAML.
    pub profile_merge_yaml: Option<String>,
    /// Optional per-profile JS override script.
    pub profile_script: Option<String>,
    /// Optional global declarative Merge YAML.
    pub global_merge_yaml: Option<String>,
    /// Optional global JS override script.
    pub global_script: Option<String>,
    /// Quick rules prepended ahead of profile/merged rules.
    pub quick_rules: Vec<String>,
    /// Runtime control-plane and listener overrides.
    pub runtime: RuntimeInjectionConfig,
}

/// Output of an in-memory [`crate::CompilerPipeline::compile_to_yaml`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledConfig {
    /// Final rendered YAML ready for kernel validation and execution.
    pub yaml: String,
    /// Final compiled JSON/YAML AST object.
    pub document: serde_json::Value,
    /// Logs emitted across all executed stages.
    pub logs: Vec<StageLog>,
}

/// Output of a preflight-verified atomic [`crate::CompilerPipeline::compile_and_commit`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedConfig {
    /// Path to the newly committed `active.yaml`.
    pub active_path: PathBuf,
    /// Path to `last_known_good.yaml` if a previous `active.yaml` was backed up.
    pub backup_path: Option<PathBuf>,
    /// Final rendered YAML written to `active.yaml`.
    pub yaml: String,
    /// Logs emitted across all executed stages.
    pub logs: Vec<StageLog>,
}
