//! Typed CQRS [`AppCommand`] messages organized by domain and [`CommandBus`] client handle.

mod activity;
mod kernel;
mod maintenance;
mod profiles;
mod proxies;
mod settings;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use verve_compiler::{CompileDiagnostic, IgnoredFieldChange, StageLog};

use crate::error::CoreError;

pub use activity::{ActivityCommand, ConnectionSelection, DisconnectReport};
pub use kernel::KernelCommand;
pub use maintenance::MaintenanceCommand;
pub use profiles::{ProfileCommand, QuickRuleAction, QuickRuleChange};
pub use proxies::{
    ProbeTarget, ProviderBatchUpdateReport, ProxyCommand, TargetProbeOutcome, TargetProbeReport,
};
pub use settings::SettingsCommand;

/// Filesystem paths for Verve's managed application directories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppDirectories {
    /// Root application data directory containing `settings.toml` and `local.toml`.
    pub data_dir: PathBuf,
    /// Rotated application log files directory (`logs/`).
    pub logs_dir: PathBuf,
    /// Compiled runtime artifacts and kernel working directory (`runtime/`).
    pub runtime_dir: PathBuf,
    /// Imported profile YAML directory (`profiles/`).
    pub profiles_dir: PathBuf,
    /// Merge YAML and JS override scripts directory (`overrides/`).
    pub overrides_dir: PathBuf,
    /// Default directory for local encrypted backups (`backups/`).
    pub backups_dir: PathBuf,
}

/// Map of proxy node names to their measured round-trip latency in milliseconds (`None` if failed/timed out).
pub type BatchDelayResults = BTreeMap<String, Option<u16>>;

/// Target file or runtime artifact for reading, editing, resolving, or previewing overrides.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverrideTarget {
    /// Raw profile YAML stored in `profiles/` for the given profile ID.
    ProfileRaw(String),
    /// Per-profile declarative Merge YAML stored in `overrides/` for the given profile ID.
    ProfileMerge(String),
    /// Per-profile JavaScript override script stored in `overrides/` for the given profile ID.
    ProfileScript(String),
    /// Global declarative Merge YAML (`overrides/global.merge.yaml`).
    GlobalMerge,
    /// Global JavaScript override script (`overrides/global.script.js`).
    GlobalScript,
    /// Read-only compiled runtime artifact (`runtime/active.yaml`).
    ActiveRuntimeYaml,
}

/// Structured compilation and preflight report returned by override save/preview commands.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OverrideCompileReport {
    /// Whether compilation and preflight succeeded without diagnostics.
    pub valid: bool,
    /// All diagnostics emitted during compilation or kernel preflight, including a failure of
    /// the override being saved or previewed.
    pub diagnostics: Vec<CompileDiagnostic>,
    /// Other overrides that failed and were skipped; the compiled configuration was still
    /// produced without them.
    #[serde(default)]
    pub warnings: Vec<CompileDiagnostic>,
    /// Stage and JS console logs captured during compilation (preserved on failure).
    pub logs: Vec<StageLog>,
    /// Structured app-controlled field edits attempted by override stages that runtime injection
    /// will overwrite.
    #[serde(default)]
    pub ignored_changes: Vec<IgnoredFieldChange>,
    /// Final rendered YAML when `valid` is `true`.
    pub compiled_yaml: Option<String>,
}

/// Result summary returned by [`CommandBus::refresh_all_profiles`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BatchRefreshResult {
    /// Remote profile IDs that refreshed successfully.
    pub updated: Vec<String>,
    /// `(profile_id, error_message)` pairs for remote profiles that failed to refresh.
    pub failed: Vec<(String, String)>,
}

/// Lifecycle action dispatched against the privileged `verve-service` daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceControlAction {
    /// Probe the `verve-service` IPC endpoint and publish `RuntimeSlice::service_status`.
    CheckStatus,
    /// Install `verve-service` into the host OS service manager and re-probe its status.
    Install,
    /// Install or repair `verve-service`, and once healthy atomically promote Service Mode and enable TUN.
    InstallAndEnableTun,
    /// Uninstall `verve-service` from the host OS service manager and re-probe its status.
    Uninstall,
}

/// Serialized write/action commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum AppCommand {
    /// Profile registry, remote subscriptions, overrides, and quick-rule commands.
    Profile(ProfileCommand),
    /// Kernel lifecycle, routing mode, system proxy, TUN, DNS, and external controller commands.
    Kernel(KernelCommand),
    /// Proxy group selection, unfix, latency testing, and proxy provider commands.
    Proxy(ProxyCommand),
    /// Active connections, routing rules, logs, and egress IP commands.
    Activity(ActivityCommand),
    /// Appearance, locale, auto-launch, service mode, silent start, hotkeys, and exit behavior commands.
    Settings(SettingsCommand),
    /// Backups, WebDAV sync, log retention, updates, diagnostics, memory trim, and shutdown commands.
    Maintenance(MaintenanceCommand),
}

/// Clonable client handle for dispatching commands into [`crate::AppCoordinator`].
#[derive(Debug, Clone)]
pub struct CommandBus {
    tx: mpsc::Sender<AppCommand>,
}

impl CommandBus {
    pub(crate) fn new(tx: mpsc::Sender<AppCommand>) -> Self {
        Self { tx }
    }

    /// Dispatches a raw [`AppCommand`] asynchronously, waiting for queue capacity if full.
    pub async fn dispatch(&self, command: AppCommand) -> Result<(), CoreError> {
        self.tx
            .send(command)
            .await
            .map_err(|_| CoreError::ChannelClosed)
    }

    /// Attempts to enqueue a raw [`AppCommand`] without awaiting (fire-and-forget).
    pub fn try_dispatch(&self, command: AppCommand) -> Result<(), CoreError> {
        self.tx
            .try_send(command)
            .map_err(|_| CoreError::ChannelClosed)
    }

    pub(crate) async fn call<R>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<R, CoreError>>) -> AppCommand,
    ) -> Result<R, CoreError> {
        let (tx, rx) = oneshot::channel();
        let command = build(tx);
        self.tx
            .send(command)
            .await
            .map_err(|_| CoreError::ChannelClosed)?;
        rx.await.map_err(|_| CoreError::ChannelClosed)?
    }
}
