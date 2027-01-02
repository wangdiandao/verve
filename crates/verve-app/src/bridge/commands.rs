//! Asynchronous command dispatcher bridging GPUI actions to [`CommandBus`] on Tokio.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use verve_core::compiler::StageTrial;
use verve_core::config::{
    DnsConfig, ExternalControllerConfig, HotkeysConfig, ProfileEntry, ProfileSource, TunConfig,
    WebDavConfig,
};
use verve_core::kernel::{DnsQueryResult, ProviderKind, ProxyMode};
use verve_core::sync::{BackupMeta, LocalSafetySnapshot};
use verve_core::sys::HotkeySyncReport;
use verve_core::{
    AppDirectories, BatchRefreshResult, ClientImportPart, ClientImportPlan, ClientImportReport,
    CommandBus, CoreError, DiagnosticPreview, ExitIpInfo, ImportClient, OverrideCompileReport,
    OverrideTarget, ServiceControlAction, ServiceStatus, SnapshotStore, UpdateCheckResult,
};

/// Optional one-click action rendered inside a transient shell snackbar (in-memory only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastAction {
    /// Activate the profile with the given identifier immediately.
    ActivateProfile(String),
    /// Refresh the remote profile with the given identifier immediately.
    RefreshProfile(String),
}

/// Transient user-facing notification forwarded to shell snackbars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastNotification {
    /// Human-readable notification message.
    pub message: String,
    /// When `true`, rendered with danger/error tone; otherwise neutral/info tone.
    pub is_error: bool,
    /// Optional interactive action rendered alongside the message.
    pub action: Option<ToastAction>,
}

/// Number of most recent error messages / toasts retained while no window drains them (for
/// example while the app lives only in the tray). Older entries are evicted first.
pub const NOTIFICATION_BACKLOG_CAPACITY: usize = 32;

/// Maximum number of backlog toasts replayed when a window (re)opens.
pub const TOAST_REPLAY_LIMIT: usize = 3;

/// Coalesces a toast backlog accumulated while no window was open: removes duplicate messages
/// (keeping the most recent occurrence) and keeps only the latest [`TOAST_REPLAY_LIMIT`] entries
/// in their original order.
pub fn coalesce_toast_backlog(backlog: Vec<ToastNotification>) -> Vec<ToastNotification> {
    let mut kept: Vec<ToastNotification> = Vec::new();
    for toast in backlog.into_iter().rev() {
        if kept.iter().any(|seen| {
            seen.message == toast.message
                && seen.is_error == toast.is_error
                && seen.action == toast.action
        }) {
            continue;
        }
        kept.push(toast);
        if kept.len() == TOAST_REPLAY_LIMIT {
            break;
        }
    }
    kept.reverse();
    kept
}

/// Extracts only the host (and optional port) from a subscription URL so secret query tokens
/// or path credentials are never included in user-facing toasts.
#[must_use]
pub fn redact_toast_host(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    let host_part = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host_part.is_empty() {
        "***".to_owned()
    } else {
        host_part.to_owned()
    }
}

/// Formats and dispatches unified feedback for a completed remote/deep-link profile import.
///
/// - On `Ok(entry)`: auto-activates when `had_active_profile` is `false`, otherwise attaches a
///   one-click [`ToastAction::ActivateProfile`] action; emits a host-redacted info toast and
///   returns `Some(entry.id)` to focus/highlight in the Profiles view.
/// - On `Err(CoreError::DuplicateSubscription { profile_id, name })`: emits an informational
///   toast with a one-click [`ToastAction::RefreshProfile`] action and returns `Some(profile_id)`
///   to focus/highlight the existing profile card.
/// - On any other error: emits a localized error toast and returns `None`.
pub fn apply_remote_import_feedback(
    commands: &CommandDispatcher,
    result: &Result<ProfileEntry, CoreError>,
    had_active_profile: bool,
) -> Option<String> {
    match result {
        Ok(entry) => {
            let host = match &entry.source {
                ProfileSource::Remote { url, .. } => redact_toast_host(url),
                ProfileSource::Local => entry.file_name.clone(),
            };
            if had_active_profile {
                commands.notify_info_with_action(
                    rust_i18n::t!(
                        "profiles.imported_remote_toast",
                        name = entry.name.as_str(),
                        host = host.as_str()
                    )
                    .into_owned(),
                    ToastAction::ActivateProfile(entry.id.clone()),
                );
            } else {
                commands.activate_profile(entry.id.clone());
                commands.notify_info(
                    rust_i18n::t!(
                        "profiles.imported_and_activated_toast",
                        name = entry.name.as_str(),
                        host = host.as_str()
                    )
                    .into_owned(),
                );
            }
            Some(entry.id.clone())
        }
        Err(CoreError::DuplicateSubscription { profile_id, name }) => {
            commands.notify_info_with_action(
                rust_i18n::t!(
                    "profiles.duplicate_subscription_toast",
                    name = name.as_str()
                )
                .into_owned(),
                ToastAction::RefreshProfile(profile_id.clone()),
            );
            Some(profile_id.clone())
        }
        Err(err) => {
            commands.notify_core_error(err);
            None
        }
    }
}

/// Clonable command dispatcher used by GPUI views and the tray controller.
///
/// Spawns async [`CommandBus`] invocations onto the Tokio runtime and forwards any
/// returned [`CoreError`] message (or info notifications) to active shell snackbars.
///
/// Notification channels are bounded ring buffers: when full, the oldest entry is evicted so the
/// latest failures (for example from tray actions while the window is hidden) are never lost.
#[derive(Clone)]
pub struct CommandDispatcher {
    bus: CommandBus,
    tokio: tokio::runtime::Handle,
    error_tx: async_channel::Sender<String>,
    error_rx: async_channel::Receiver<String>,
    toast_tx: async_channel::Sender<ToastNotification>,
    toast_rx: async_channel::Receiver<ToastNotification>,
    profile_focus_tx: async_channel::Sender<String>,
    profile_focus_rx: async_channel::Receiver<String>,
}

impl CommandDispatcher {
    pub(crate) async fn review_inbounds(
        &self,
        id: String,
    ) -> Result<Option<verve_core::InboundReview>, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.review_inbounds(id).await })
            .await
    }

    pub(crate) async fn set_inbound_grant(
        &self,
        review: verve_core::InboundReview,
        allow: bool,
    ) -> Result<verve_core::InboundReview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_inbound_grant(review, allow).await })
            .await
    }

    /// Creates a new [`CommandDispatcher`] bound to `bus` and `tokio`.
    pub fn new(bus: CommandBus, tokio: tokio::runtime::Handle) -> Self {
        let (error_tx, error_rx) = async_channel::bounded(NOTIFICATION_BACKLOG_CAPACITY);
        let (toast_tx, toast_rx) = async_channel::bounded(NOTIFICATION_BACKLOG_CAPACITY);
        let (profile_focus_tx, profile_focus_rx) = async_channel::bounded(8);
        Self {
            bus,
            tokio,
            error_tx,
            error_rx,
            toast_tx,
            toast_rx,
            profile_focus_tx,
            profile_focus_rx,
        }
    }

    /// Returns a receiver yielding formatted error messages from failed commands.
    pub fn subscribe_errors(&self) -> async_channel::Receiver<String> {
        self.error_rx.clone()
    }

    /// Returns a receiver yielding both error and informational [`ToastNotification`]s.
    pub fn subscribe_toasts(&self) -> async_channel::Receiver<ToastNotification> {
        self.toast_rx.clone()
    }

    /// Returns a receiver yielding profile IDs to navigate to and highlight in the Profiles view.
    pub fn subscribe_profile_focus(&self) -> async_channel::Receiver<String> {
        self.profile_focus_rx.clone()
    }

    /// Signals the active shell window to navigate to Profiles and highlight `profile_id`.
    pub fn notify_profile_focus(&self, profile_id: impl Into<String>) {
        let _ = self.profile_focus_tx.force_send(profile_id.into());
    }

    /// Emits a non-error informational/success toast notification to active shell snackbars.
    pub fn notify_info(&self, message: impl Into<String>) {
        let _ = self.toast_tx.force_send(ToastNotification {
            message: message.into(),
            is_error: false,
            action: None,
        });
    }

    /// Emits a non-error informational toast with an interactive [`ToastAction`] button.
    pub fn notify_info_with_action(&self, message: impl Into<String>, action: ToastAction) {
        let _ = self.toast_tx.force_send(ToastNotification {
            message: message.into(),
            is_error: false,
            action: Some(action),
        });
    }

    /// Emits an error toast notification to active shell snackbars.
    pub fn notify_error(&self, message: impl Into<String>) {
        publish_error(&self.error_tx, &self.toast_tx, message.into());
    }

    /// Formats `err` for the active UI locale and emits an error toast notification.
    pub fn notify_core_error(&self, err: &CoreError) {
        self.notify_error(crate::i18n::localize_core_error(err));
    }

    /// Returns a reference to the underlying [`CommandBus`].
    pub fn bus(&self) -> &CommandBus {
        &self.bus
    }

    /// Returns a reference to the Tokio runtime handle.
    pub fn tokio_handle(&self) -> &tokio::runtime::Handle {
        &self.tokio
    }

    /// Switches the global proxy routing mode (`Rule`, `Global`, `Direct`).
    pub fn set_proxy_mode(&self, mode: ProxyMode) {
        let bus = self.bus.clone();
        self.spawn_unit(
            "set_proxy_mode",
            async move { bus.set_proxy_mode(mode).await },
        );
    }

    /// Enables or disables OS system proxy takeover.
    pub fn set_system_proxy(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_system_proxy", async move {
            bus.set_system_proxy(enabled).await
        });
    }

    /// Enables or disables OS system proxy takeover on Tokio and awaits completion.
    pub async fn request_set_system_proxy(&self, enabled: bool) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_system_proxy(enabled).await })
            .await
    }

    /// Enables or disables TUN virtual interface capture.
    pub fn set_tun_enabled(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_tun_enabled", async move {
            bus.set_tun_enabled(enabled).await
        });
    }

    /// Enables or disables TUN virtual interface capture on Tokio and awaits completion.
    pub async fn request_set_tun_enabled(&self, enabled: bool) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_tun_enabled(enabled).await })
            .await
    }

    /// Starts the supervised proxy kernel process.
    pub fn start_kernel(&self) {
        let bus = self.bus.clone();
        self.spawn_result("start_kernel", async move { bus.start_kernel().await });
    }

    /// Starts the supervised proxy kernel process on Tokio and awaits its PID.
    pub async fn request_start_kernel(&self) -> Result<u32, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.start_kernel().await })
            .await
    }

    /// Stops the supervised proxy kernel process.
    pub fn stop_kernel(&self) {
        let bus = self.bus.clone();
        self.spawn_unit("stop_kernel", async move { bus.stop_kernel().await });
    }

    /// Stops the supervised proxy kernel process on Tokio and awaits completion.
    pub async fn request_stop_kernel(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.stop_kernel().await })
            .await
    }

    /// Restarts the supervised proxy kernel process cleanly.
    pub fn restart_kernel(&self) {
        let bus = self.bus.clone();
        self.spawn_result("restart_kernel", async move { bus.restart_kernel().await });
    }

    /// Restarts the supervised proxy kernel process cleanly on Tokio and awaits its new PID.
    pub async fn request_restart_kernel(&self) -> Result<u32, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.restart_kernel().await })
            .await
    }

    /// Refreshes proxy group and node topology from the running kernel.
    pub fn refresh_proxies(&self) {
        let bus = self.bus.clone();
        self.spawn_result(
            "refresh_proxies",
            async move { bus.refresh_proxies().await },
        );
    }

    /// Selects `node` within selector `group`.
    pub fn select_proxy(&self, group: impl Into<String>, node: impl Into<String>) {
        let bus = self.bus.clone();
        let group = group.into();
        let node = node.into();
        self.spawn_unit("select_proxy", async move {
            bus.select_proxy(group, node).await
        });
    }

    /// Probes round-trip latency for `node` against `url` with `timeout`.
    pub fn test_delay(&self, node: impl Into<String>, url: impl Into<String>, timeout: Duration) {
        let bus = self.bus.clone();
        let node = node.into();
        let url = url.into();
        self.spawn_result("test_delay", async move {
            bus.test_delay(node, url, timeout).await
        });
    }

    /// Concurrently probes round-trip latency for all leaf nodes inside `group`.
    pub fn test_group_delay(
        &self,
        group: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) {
        let bus = self.bus.clone();
        let group = group.into();
        let url = url.into();
        self.spawn_result("test_group_delay", async move {
            bus.test_group_delay(group, url, timeout).await
        });
    }

    /// Concurrently probes round-trip latency for all unique leaf nodes across visible groups.
    pub fn test_all_groups_delay(&self, url: impl Into<String>, timeout: Duration) {
        let bus = self.bus.clone();
        let url = url.into();
        self.spawn_result("test_all_groups_delay", async move {
            bus.test_all_groups_delay(url, timeout).await
        });
    }

    /// Imports or updates a local profile YAML (and optional merge overlay).
    pub fn import_local_profile(
        &self,
        id: impl Into<String>,
        name: impl Into<String>,
        raw_yaml: impl Into<String>,
        merge_yaml: Option<String>,
    ) {
        let bus = self.bus.clone();
        let id = id.into();
        let name = name.into();
        let raw_yaml = raw_yaml.into();
        self.spawn_result("import_local_profile", async move {
            bus.import_local_profile(id, name, raw_yaml, merge_yaml)
                .await
        });
    }

    /// Imports a local YAML profile and activates it sequentially once registered.
    pub fn import_local_profile_and_activate(
        &self,
        id: impl Into<String>,
        name: impl Into<String>,
        raw_yaml: impl Into<String>,
        merge_yaml: Option<String>,
    ) {
        let bus = self.bus.clone();
        let id = id.into();
        let name = name.into();
        let raw_yaml = raw_yaml.into();
        self.spawn_result("import_local_profile_and_activate", async move {
            let entry = bus
                .import_local_profile(id, name, raw_yaml, merge_yaml)
                .await?;
            bus.activate_profile(entry.id).await
        });
    }

    /// Downloads, validates, and registers a remote YAML subscription profile.
    pub fn import_remote_profile(&self, url: impl Into<String>, name: Option<String>) {
        let bus = self.bus.clone();
        let url = url.into();
        self.spawn_result("import_remote_profile", async move {
            bus.import_remote_profile(url, name).await
        });
    }

    /// Parses a `clash://`, `clash-verge://`, or `verve://` deep-link URL and imports the remote
    /// subscription.
    pub fn import_deep_link(&self, deep_link_url: impl Into<String>) {
        let bus = self.bus.clone();
        let deep_link_url = deep_link_url.into();
        self.spawn_result("import_deep_link", async move {
            bus.import_deep_link(deep_link_url).await
        });
    }

    /// Imports a deep-link URL and emits structured B5 feedback: auto-activates when no profile is
    /// active, attaches an Activate/Update snackbar action, and signals the shell to navigate to
    /// Profiles and highlight the target card.
    pub fn import_deep_link_with_feedback(
        &self,
        deep_link_url: impl Into<String>,
        snapshots: Arc<SnapshotStore>,
    ) {
        let bus = self.bus.clone();
        let commands = self.clone();
        let deep_link_url = deep_link_url.into();
        self.tokio.spawn(async move {
            let result = bus.import_deep_link(deep_link_url).await;
            let had_active = snapshots.snapshot().profiles.active_profile_id.is_some();
            if let Some(target_id) = apply_remote_import_feedback(&commands, &result, had_active) {
                commands.notify_profile_focus(target_id);
            }
        });
    }

    /// Re-fetches and validates an existing remote subscription profile.
    pub fn refresh_profile(&self, profile_id: impl Into<String>) {
        let bus = self.bus.clone();
        let profile_id = profile_id.into();
        self.spawn_result("refresh_profile", async move {
            bus.refresh_profile(profile_id).await
        });
    }

    /// Deletes a profile, its files, and SQLite metadata.
    pub fn delete_profile(&self, profile_id: impl Into<String>) {
        let bus = self.bus.clone();
        let profile_id = profile_id.into();
        self.spawn_unit("delete_profile", async move {
            bus.delete_profile(profile_id).await
        });
    }

    /// Compiles, preflight-validates, and activates `profile_id`.
    pub fn activate_profile(&self, profile_id: impl Into<String>) {
        let bus = self.bus.clone();
        let profile_id = profile_id.into();
        self.spawn_result("activate_profile", async move {
            bus.activate_profile(profile_id).await
        });
    }

    /// Validates and persists inbound network settings, re-applying system proxy and reloading if running.
    pub fn update_network_settings(
        &self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) {
        let bus = self.bus.clone();
        self.spawn_unit("update_network_settings", async move {
            bus.update_network_settings(mixed_port, allow_lan, ipv6, system_proxy_bypass)
                .await
        });
    }

    /// Validates and persists inbound network settings on Tokio and awaits completion.
    pub async fn request_update_network_settings(
        &self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move {
            bus.update_network_settings(mixed_port, allow_lan, ipv6, system_proxy_bypass)
                .await
        })
        .await
    }

    /// Updates OS default bypass, System Proxy Guard, and TUN/sysproxy coexistence policies.
    pub fn update_sysproxy_policy(
        &self,
        use_default_bypass: Option<bool>,
        sysproxy_guard_enabled: Option<bool>,
        sysproxy_guard_interval_secs: Option<u64>,
        auto_disable_sysproxy_on_tun: Option<bool>,
    ) {
        let bus = self.bus.clone();
        self.spawn_unit("update_sysproxy_policy", async move {
            bus.update_sysproxy_policy(
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
            )
            .await
        });
    }

    /// Change the machine-local system proxy mode and await any live switch.
    pub async fn request_system_proxy_pac(
        &self,
        url: Option<verve_core::config::PacUrl>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_system_proxy_pac(url).await })
            .await
    }

    /// Updates OS default bypass, System Proxy Guard, and TUN/sysproxy coexistence policies on Tokio
    /// and awaits completion.
    pub async fn request_update_sysproxy_policy(
        &self,
        use_default_bypass: Option<bool>,
        sysproxy_guard_enabled: Option<bool>,
        sysproxy_guard_interval_secs: Option<u64>,
        auto_disable_sysproxy_on_tun: Option<bool>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move {
            bus.update_sysproxy_policy(
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
            )
            .await
        })
        .await
    }

    /// Enables or disables OS-aware default bypass merging for system proxy takeover.
    pub fn set_use_default_bypass(&self, enabled: bool) {
        self.update_sysproxy_policy(Some(enabled), None, None, None);
    }

    /// Enables or disables the periodic System Proxy Guard and optionally updates its interval.
    pub fn set_sysproxy_guard(&self, enabled: bool, interval_secs: Option<u64>) {
        self.update_sysproxy_policy(None, Some(enabled), interval_secs, None);
    }

    /// Enables or disables automatic system proxy deactivation when TUN mode turns on.
    pub fn set_auto_disable_sysproxy_on_tun(&self, enabled: bool) {
        self.update_sysproxy_policy(None, None, None, Some(enabled));
    }

    /// Probe a trusted candidate on Tokio without changing the running kernel.
    pub async fn check_mihomo(
        &self,
        path: PathBuf,
    ) -> Result<verve_core::kernel_compatibility::Report, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.check_mihomo(path).await })
            .await
    }

    /// Apply the checked candidate or clear the override for automatic discovery.
    pub async fn apply_mihomo(
        &self,
        report: Option<verve_core::kernel_compatibility::Report>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move {
            match report {
                Some(report) => bus.apply_checked_mihomo(report).await,
                None => bus.set_mihomo_binary_path(None).await,
            }
        })
        .await
    }

    /// Validates and persists TUN parameters and device interface name.
    pub fn update_tun_settings(&self, tun: TunConfig, tun_interface_name: Option<String>) {
        let bus = self.bus.clone();
        self.spawn_unit("update_tun_settings", async move {
            bus.update_tun_settings(tun, tun_interface_name).await
        });
    }

    /// Validates and persists TUN parameters and device interface name on Tokio and awaits completion.
    pub async fn request_update_tun_settings(
        &self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_tun_settings(tun, tun_interface_name).await })
            .await
    }

    /// Persists `syncable.theme_mode` (`"light"`, `"dark"`, or `"system"`).
    pub fn set_theme_mode(&self, mode: impl Into<String>) {
        let bus = self.bus.clone();
        let mode = mode.into();
        self.spawn_unit(
            "set_theme_mode",
            async move { bus.set_theme_mode(mode).await },
        );
    }

    /// Persists optional Material 3 dynamic-color seed ARGB (`0xFFRRGGBB`) in `settings.toml`.
    pub fn set_theme_seed_color(&self, seed_argb: Option<u32>) {
        let bus = self.bus.clone();
        self.spawn_unit("set_theme_seed_color", async move {
            bus.set_theme_seed_color(seed_argb).await
        });
    }

    /// Follow system contrast or force high contrast.
    pub fn set_high_contrast(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_high_contrast", async move {
            bus.set_high_contrast(enabled).await
        });
    }

    /// Restore the default theme, accent, density and contrast.
    pub fn reset_appearance(&self) {
        let bus = self.bus.clone();
        self.spawn_unit(
            "reset_appearance",
            async move { bus.reset_appearance().await },
        );
    }

    /// Validates and persists machine-local UI density (`"compact"`, `"standard"`, or
    /// `"comfortable"`) in `local.toml`.
    pub fn set_ui_density(&self, density: impl Into<String>) {
        let bus = self.bus.clone();
        let density = density.into();
        self.spawn_unit("set_ui_density", async move {
            bus.set_ui_density(density).await
        });
    }

    /// Validates and persists the machine-local preferred terminal proxy shell
    /// (`local.terminal_shell`) in `local.toml` (`None` resets to platform default).
    pub fn set_terminal_shell(&self, shell: Option<String>) {
        let bus = self.bus.clone();
        self.spawn_unit("set_terminal_shell", async move {
            bus.set_terminal_shell(shell).await
        });
    }

    /// Persists the optional dynamic-color seed ARGB on Tokio and awaits completion.
    pub async fn request_set_theme_seed_color(
        &self,
        seed_argb: Option<u32>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_theme_seed_color(seed_argb).await })
            .await
    }

    /// Persists `syncable.locale` (`"zh-CN"` or `"en-US"`).
    pub fn set_locale(&self, locale: impl Into<String>) {
        let bus = self.bus.clone();
        let locale = locale.into();
        self.spawn_unit("set_locale", async move { bus.set_locale(locale).await });
    }

    /// Toggles OS login auto-launch and persists `local.auto_launch`.
    pub fn set_auto_launch(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_auto_launch", async move {
            bus.set_auto_launch(enabled).await
        });
    }

    /// Persists `local.service_mode_enabled` and synchronizes kernel supervision.
    pub fn set_service_mode(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_service_mode", async move {
            bus.set_service_mode(enabled).await
        });
    }

    /// Persists `local.service_mode_enabled` and synchronizes kernel supervision on Tokio,
    /// awaiting completion.
    pub async fn request_set_service_mode(&self, enabled: bool) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_service_mode(enabled).await })
            .await
    }

    /// Dispatches a `verve-service` lifecycle action (`CheckStatus`, `Install`, `Uninstall`).
    pub fn service_action(&self, action: ServiceControlAction) {
        let bus = self.bus.clone();
        self.spawn_result(
            "service_action",
            async move { bus.service_action(action).await },
        );
    }

    /// Dispatches a `verve-service` lifecycle action on Tokio and awaits the resulting [`ServiceStatus`].
    pub async fn request_service_action(
        &self,
        action: ServiceControlAction,
    ) -> Result<ServiceStatus, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.service_action(action).await })
            .await
    }

    /// Refreshes active routing rules and rule providers into `ActivitySlice`.
    pub fn refresh_rules(&self) {
        let bus = self.bus.clone();
        self.spawn_result("refresh_rules", async move { bus.refresh_rules().await });
    }

    /// Refreshes all registered remote subscription profiles.
    pub fn refresh_all_profiles(&self) {
        let bus = self.bus.clone();
        self.spawn_result("refresh_all_profiles", async move {
            bus.refresh_all_profiles().await
        });
    }

    /// Updates profile metadata (display name and remote subscription HTTP options).
    #[allow(clippy::too_many_arguments)]
    pub fn update_profile_meta(
        &self,
        profile_id: impl Into<String>,
        name: impl Into<String>,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
        accept_invalid_certs: bool,
    ) {
        let bus = self.bus.clone();
        let profile_id = profile_id.into();
        let name = name.into();
        self.spawn_unit("update_profile_meta", async move {
            bus.update_profile_meta(
                profile_id,
                name,
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                accept_invalid_certs,
            )
            .await
        });
    }

    /// Enables or disables global declarative Merge YAML and/or global JS override scripts.
    pub fn set_global_overrides_enabled(
        &self,
        merge_enabled: Option<bool>,
        script_enabled: Option<bool>,
    ) {
        let bus = self.bus.clone();
        self.spawn_unit("set_global_overrides_enabled", async move {
            bus.set_global_overrides_enabled(merge_enabled, script_enabled)
                .await
        });
    }

    /// Validates, deduplicates, prepends, and persists a declarative quick rule.
    pub fn add_quick_rule(&self, rule: impl Into<String>) {
        let bus = self.bus.clone();
        let rule = rule.into();
        self.spawn_unit(
            "add_quick_rule",
            async move { bus.add_quick_rule(rule).await },
        );
    }

    /// Removes a declarative quick rule and recompiles/reloads if active.
    pub fn remove_quick_rule(&self, rule: impl Into<String>) {
        let bus = self.bus.clone();
        let rule = rule.into();
        self.spawn_unit("remove_quick_rule", async move {
            bus.remove_quick_rule(rule).await
        });
    }

    /// Closes a specific active connection (`Some(id)`) or all active connections (`None`).
    pub fn close_connection(&self, id: Option<String>) {
        let bus = self.bus.clone();
        self.spawn_unit(
            "close_connection",
            async move { bus.close_connection(id).await },
        );
    }

    /// Shows the result of disconnecting the confirmed selection.
    pub fn disconnect_selection(&self, selection: verve_core::ConnectionSelection) {
        let dispatcher = self.clone();
        self.spawn_unit("disconnect_selection", async move {
            let result = dispatcher.bus.disconnect_selection(selection).await?;
            dispatcher.notify_info(
                rust_i18n::t!(
                    "activity.connections.disconnect_report",
                    disconnected = result.disconnected,
                    gone = result.gone,
                    failed = result.failed,
                    skipped = result.skipped
                )
                .into_owned(),
            );
            Ok(())
        });
    }

    pub(crate) async fn usage_history(
        &self,
        period: verve_core::config::UsagePeriod,
    ) -> Result<verve_core::UsageHistory, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.usage_history(period, 0..i64::MAX).await })
            .await
    }
    pub(crate) async fn set_usage_scope(
        &self,
        scope: verve_core::UsageScope,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_usage_scope(scope).await })
            .await
    }

    pub(crate) async fn usage_details(
        &self,
        period: verve_core::config::UsagePeriod,
        dimension: verve_core::config::UsageDimension,
    ) -> Result<Vec<verve_core::config::UsageDetailBucket>, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.usage_details(period, 0..i64::MAX, dimension).await })
            .await
    }

    pub(crate) async fn set_usage_recording(&self, enabled: bool) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_usage_recording(enabled).await })
            .await
    }
    pub(crate) async fn clear_usage_history(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.clear_usage_history().await })
            .await
    }

    /// Clears the in-memory log buffer in `ActivitySlice`.
    pub fn clear_logs(&self) {
        let bus = self.bus.clone();
        self.spawn_unit("clear_logs", async move { bus.clear_logs().await });
    }

    /// Updates a single external proxy or rule provider and refreshes its snapshot slice.
    pub fn update_provider(&self, kind: ProviderKind, name: impl Into<String>) {
        let bus = self.bus.clone();
        let name = name.into();
        self.spawn_unit("update_provider", async move {
            bus.update_provider(kind, name).await
        });
    }

    /// Updates all external providers of `kind` with bounded concurrency and refreshes their snapshot slice.
    pub fn update_all_providers(&self, kind: ProviderKind) {
        let bus = self.bus.clone();
        self.spawn_result("update_all_providers", async move {
            bus.update_all_providers(kind).await
        });
    }

    /// Fetches external proxy providers from the kernel and updates `ProxiesSlice::providers`.
    pub fn refresh_proxy_providers(&self) {
        let bus = self.bus.clone();
        self.spawn_result("refresh_proxy_providers", async move {
            bus.refresh_proxy_providers().await
        });
    }

    /// Runs a health check across all nodes in external proxy provider `name`.
    pub fn health_check_proxy_provider(
        &self,
        name: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) {
        let bus = self.bus.clone();
        let name = name.into();
        let url = url.into();
        self.spawn_unit("health_check_proxy_provider", async move {
            bus.health_check_proxy_provider(name, url, timeout).await
        });
    }

    /// Reads the raw text of a profile, override file, or `runtime/active.yaml` on Tokio.
    pub async fn read_override_content(&self, target: OverrideTarget) -> Result<String, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.read_override_content(target).await })
            .await
    }

    /// Atomically saves an override/profile file, validates compilation, and reloads if active.
    pub async fn save_override_content(
        &self,
        target: OverrideTarget,
        content: String,
    ) -> Result<OverrideCompileReport, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.save_override_content(target, content).await })
            .await
    }

    /// Runs a pure in-memory dry-run compilation substituting an optional unsaved draft.
    pub async fn preview_compile(
        &self,
        profile_id: Option<String>,
        draft: Option<(OverrideTarget, String)>,
    ) -> Result<OverrideCompileReport, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.preview_compile(profile_id, draft).await })
            .await
    }

    /// Trial-runs a Merge / Script draft against the configuration just before that override.
    pub async fn trial_override(
        &self,
        target: OverrideTarget,
        content: String,
    ) -> Result<StageTrial, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.trial_override(target, content).await })
            .await
    }

    /// Resolves (creating an empty file for missing editable targets) the path of `target`.
    pub async fn resolve_override_file_path(
        &self,
        target: OverrideTarget,
    ) -> Result<PathBuf, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.resolve_override_file_path(target).await })
            .await
    }

    /// Re-fetches and validates an existing remote subscription profile on Tokio and awaits completion.
    pub async fn request_refresh_profile(
        &self,
        profile_id: impl Into<String>,
    ) -> Result<ProfileEntry, CoreError> {
        let bus = self.bus.clone();
        let profile_id = profile_id.into();
        self.call_on_tokio(async move { bus.refresh_profile(profile_id).await })
            .await
    }

    pub(crate) async fn review_network(
        &self,
    ) -> Result<verve_core::NetworkBindingReview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.review_network().await })
            .await
    }

    pub(crate) async fn bind_network(
        &self,
        review: verve_core::NetworkBindingReview,
        profile_id: Option<String>,
    ) -> Result<verve_core::NetworkBindingReview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.bind_network(review, profile_id).await })
            .await
    }

    pub(crate) async fn node_inventory(
        &self,
        id: String,
    ) -> Result<verve_core::compiler::composition::NodeInventory, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.node_inventory(id).await })
            .await
    }

    pub(crate) async fn preview_composition(
        &self,
        id: String,
        sources: Vec<verve_core::config::composition::NodeSource>,
    ) -> Result<verve_core::CompositionPreview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.preview_composition(id, sources).await })
            .await
    }

    pub(crate) async fn apply_composition(
        &self,
        preview: verve_core::CompositionPreview,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.apply_composition(preview).await })
            .await
    }

    pub(crate) async fn subscription_history(
        &self,
        id: String,
    ) -> Result<verve_core::config::SubscriptionHistory, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.subscription_history(id).await })
            .await
    }
    pub(crate) async fn restore_subscription_revision(
        &self,
        id: String,
        revision: i64,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.restore_subscription_revision(id, revision).await })
            .await
    }

    pub(crate) async fn preview_update(
        &self,
        id: String,
    ) -> Result<verve_core::SubscriptionPreview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.preview_refresh(id).await })
            .await
    }

    pub(crate) async fn apply_update_preview(
        &self,
        preview: verve_core::SubscriptionPreview,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.apply_refresh(preview).await.map(|_| ()) })
            .await
    }

    /// Refreshes all remote profiles and returns the per-profile [`BatchRefreshResult`].
    pub async fn request_refresh_all_profiles(&self) -> Result<BatchRefreshResult, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.refresh_all_profiles().await })
            .await
    }

    /// Updates profile metadata on Tokio and awaits completion.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_update_profile_meta(
        &self,
        profile_id: String,
        name: String,
        url: Option<String>,
        update_interval_mins: Option<u32>,
        use_proxy: bool,
        user_agent: Option<String>,
        timeout_secs: Option<u64>,
        accept_invalid_certs: bool,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move {
            bus.update_profile_meta(
                profile_id,
                name,
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                accept_invalid_certs,
            )
            .await
        })
        .await
    }

    pub(crate) async fn preview_rule_library(
        &self,
        library: verve_core::config::rule_library::RuleLibrary,
    ) -> Result<verve_core::FragmentPreview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.preview_rule_library(library).await })
            .await
    }

    pub(crate) async fn apply_rule_library(
        &self,
        preview: verve_core::FragmentPreview,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.apply_rule_library(preview).await })
            .await
    }

    /// Modify an existing rule without resolving its current list position.
    pub async fn request_change_quick_rule(
        &self,
        id: String,
        change: verve_core::QuickRuleChange,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.change_quick_rule(id, change).await })
            .await
    }

    /// Edit one rule in its selected scope.
    pub async fn request_edit_quick_rule(
        &self,
        scope: Option<String>,
        rule: String,
        action: verve_core::QuickRuleAction,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.edit_quick_rule(scope, rule, action).await })
            .await
    }

    /// Adds a declarative quick rule on Tokio and awaits completion.
    pub async fn request_add_quick_rule(&self, rule: String) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.add_quick_rule(rule).await })
            .await
    }

    /// Removes a declarative quick rule on Tokio and awaits completion.
    pub async fn request_remove_quick_rule(&self, rule: String) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.remove_quick_rule(rule).await })
            .await
    }

    /// Updates kernel behavior settings (`log_level`, `unified_delay`, `auto_close_connections`,
    /// default delay probe URL and timeout).
    pub fn update_kernel_settings(
        &self,
        log_level: impl Into<String>,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: impl Into<String>,
        default_delay_test_timeout_ms: u64,
    ) {
        let bus = self.bus.clone();
        let log_level = log_level.into();
        let default_delay_test_url = default_delay_test_url.into();
        self.spawn_unit("update_kernel_settings", async move {
            bus.update_kernel_settings(
                log_level,
                unified_delay,
                auto_close_connections,
                default_delay_test_url,
                default_delay_test_timeout_ms,
            )
            .await
        });
    }

    /// Updates kernel behavior settings on Tokio and awaits completion.
    pub async fn request_update_kernel_settings(
        &self,
        log_level: impl Into<String>,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: impl Into<String>,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        let log_level = log_level.into();
        let default_delay_test_url = default_delay_test_url.into();
        self.call_on_tokio(async move {
            bus.update_kernel_settings(
                log_level,
                unified_delay,
                auto_close_connections,
                default_delay_test_url,
                default_delay_test_timeout_ms,
            )
            .await
        })
        .await
    }

    /// Toggles Mihomo `tcp-concurrent` (hot-patched via `PATCH /configs` when running).
    pub fn set_tcp_concurrent(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_tcp_concurrent", async move {
            bus.set_tcp_concurrent(enabled).await
        });
    }

    /// Updates three-state domain sniffing policy (`auto`, `on`, or `off`).
    pub fn set_sniffer_mode(&self, mode: verve_core::config::SnifferMode) {
        let bus = self.bus.clone();
        self.spawn_unit("set_sniffer_mode", async move {
            bus.set_sniffer_mode(mode).await
        });
    }

    /// Updates Mihomo `find-process-mode` (`strict`, `always`, or `off`).
    pub fn set_find_process_mode(&self, mode: impl Into<String>) {
        let bus = self.bus.clone();
        let mode = mode.into();
        self.spawn_unit("set_find_process_mode", async move {
            bus.set_find_process_mode(mode).await
        });
    }

    /// Updates automatic GeoData update check interval in days (`0`, `3`, `7`, `14`, or `30`).
    pub fn set_geo_auto_update_interval_days(&self, days: u32) {
        let bus = self.bus.clone();
        self.spawn_unit("set_geo_auto_update_interval_days", async move {
            bus.set_geo_auto_update_interval_days(days).await
        });
    }

    /// Validates and persists DNS override settings (`form` or `yaml` mode).
    pub fn update_dns_settings(&self, dns: DnsConfig) {
        let bus = self.bus.clone();
        self.spawn_unit("update_dns_settings", async move {
            bus.update_dns_settings(dns).await
        });
    }

    /// Validates and persists DNS override settings on Tokio and awaits completion.
    pub async fn request_update_dns_settings(&self, dns: DnsConfig) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_dns_settings(dns).await })
            .await
    }

    /// Triggers a kernel GeoIP/GeoSite database refresh and awaits completion.
    pub async fn request_update_geodata(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_geodata().await })
            .await
    }

    /// Resolves `name` for DNS record type `record_type` through the running kernel and awaits the result.
    pub async fn request_query_dns(
        &self,
        name: impl Into<String>,
        record_type: impl Into<String>,
    ) -> Result<DnsQueryResult, CoreError> {
        let bus = self.bus.clone();
        let name = name.into();
        let record_type = record_type.into();
        self.call_on_tokio(async move { bus.query_dns(name, record_type).await })
            .await
    }

    /// Clears the running kernel's FakeIP address mapping cache and awaits completion.
    pub async fn request_flush_fakeip_cache(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.flush_fakeip_cache().await })
            .await
    }

    /// Clears the running kernel's DNS response cache and awaits completion.
    pub async fn request_flush_dns_cache(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.flush_dns_cache().await })
            .await
    }

    /// Toggles silent tray startup (`local.silent_start`) and refreshes auto-launch args.
    pub fn set_silent_start(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_silent_start", async move {
            bus.set_silent_start(enabled).await
        });
    }

    /// Updates automatic log retention days and immediately prunes expired logs.
    pub async fn request_set_log_retention_days(&self, days: u32) -> Result<usize, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.set_log_retention_days(days).await })
            .await
    }

    /// Immediately prunes expired rotated log files.
    pub async fn request_cleanup_logs_now(&self) -> Result<usize, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.cleanup_logs_now().await })
            .await
    }

    pub(crate) async fn local_backup(
        &self,
        action: verve_core::LocalBackupAction,
    ) -> Result<verve_core::LocalBackupStatus, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.local_backup(action).await })
            .await
    }

    /// Exports an encrypted backup archive of the syncable domain to `dest_path`.
    pub async fn request_export_local_backup(
        &self,
        dest_path: PathBuf,
        passphrase: String,
    ) -> Result<BackupMeta, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.export_local_backup(dest_path, passphrase).await })
            .await
    }

    /// Prepare a local or WebDAV backup for review.
    pub(crate) async fn preview_backup_restore(
        &self,
        source: verve_core::RestoreSource,
        passphrase: Option<String>,
    ) -> Result<verve_core::RestorePreview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.preview_backup_restore(source, passphrase).await })
            .await
    }

    /// Apply exactly the reviewed archive.
    pub(crate) async fn apply_backup_restore(
        &self,
        preview: verve_core::RestorePreview,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.apply_backup_restore(preview).await })
            .await
    }

    /// Lists managed automatic local safety snapshots (`pre-restore-*` and `import-*`) sorted
    /// newest-first.
    pub async fn request_list_local_safety_snapshots(
        &self,
    ) -> Result<Vec<LocalSafetySnapshot>, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.list_local_safety_snapshots().await })
            .await
    }

    /// Restores a managed local safety snapshot by `id` (for one-click Undo Restore or reverting
    /// a multi-client import) without creating a recursive `pre-restore-*` snapshot.
    pub async fn request_restore_local_safety_snapshot(&self, id: String) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.restore_local_safety_snapshot(id).await })
            .await
    }

    /// Validates and persists machine-local WebDAV settings in `local.toml`.
    pub fn update_webdav_settings(&self, webdav: WebDavConfig) {
        let bus = self.bus.clone();
        self.spawn_unit("update_webdav_settings", async move {
            bus.update_webdav_settings(webdav).await
        });
    }

    /// Validates and persists machine-local WebDAV settings on Tokio and awaits completion.
    pub async fn request_update_webdav_settings(
        &self,
        webdav: WebDavConfig,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_webdav_settings(webdav).await })
            .await
    }

    /// Tests connectivity and authentication against `webdav`.
    pub async fn request_test_webdav_connection(
        &self,
        webdav: WebDavConfig,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.test_webdav_connection(webdav).await })
            .await
    }

    /// Encrypts and uploads a new backup snapshot to the configured WebDAV backend.
    pub async fn request_webdav_backup_now(
        &self,
        passphrase: Option<String>,
    ) -> Result<BackupMeta, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.webdav_backup_now(passphrase).await })
            .await
    }

    /// Reads an external client's data directory or backup archive (`client`'s default location
    /// when `dir` is `None`) into a read-only import plan.
    pub async fn request_plan_client_import(
        &self,
        client: ImportClient,
        dir: Option<PathBuf>,
    ) -> Result<ClientImportPlan, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.plan_client_import(client, dir).await })
            .await
    }

    /// Backs up Verve's data and applies the selected parts of a client import plan.
    pub async fn request_apply_client_import(
        &self,
        plan: ClientImportPlan,
        parts: BTreeSet<ClientImportPart>,
    ) -> Result<ClientImportReport, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.apply_client_import(plan, parts).await })
            .await
    }

    /// Lists available remote snapshots from WebDAV sorted newest-first.
    pub async fn request_webdav_list_snapshots(&self) -> Result<Vec<BackupMeta>, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.webdav_list_snapshots().await })
            .await
    }

    /// Deletes a remote WebDAV snapshot by `id`.
    pub async fn request_webdav_delete_snapshot(&self, id: String) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.webdav_delete_snapshot(id).await })
            .await
    }

    /// Queries managed application directory paths (`data`, `logs`, `runtime`, `profiles`, etc.).
    pub async fn request_get_app_directories(&self) -> Result<AppDirectories, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.get_app_directories().await })
            .await
    }

    /// Checks GitHub Releases for a newer Verve version.
    pub async fn request_check_for_updates(&self) -> Result<UpdateCheckResult, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.check_for_updates().await })
            .await
    }

    /// Persists `local.auto_check_updates` in `local.toml` and publishes `SettingsSlice`.
    pub fn set_auto_check_updates(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_auto_check_updates", async move {
            bus.set_auto_check_updates(enabled).await
        });
    }

    /// Persists `local.skipped_update_version` in `local.toml` and publishes `SettingsSlice`.
    pub fn set_skipped_update_version(&self, version: Option<String>) {
        let bus = self.bus.clone();
        self.spawn_unit("set_skipped_update_version", async move {
            bus.set_skipped_update_version(version).await
        });
    }

    /// Downloads and SHA-256 verifies the Windows NSIS installer for the latest checked release.
    pub async fn request_download_update(&self) -> Result<PathBuf, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.download_update().await })
            .await
    }

    /// Cancels any currently active update installer download.
    pub fn cancel_update_download(&self) {
        let bus = self.bus.clone();
        self.spawn_unit("cancel_update_download", async move {
            bus.cancel_update_download().await
        });
    }

    /// Launches the downloaded and verified Windows NSIS installer.
    pub async fn request_install_update(&self) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.install_update().await })
            .await
    }

    /// Resets syncable settings to defaults (preserving profiles when `preserve_profiles` is `true`).
    pub async fn request_reset_default_settings(
        &self,
        preserve_profiles: bool,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.reset_default_settings(preserve_profiles).await })
            .await
    }

    /// Persists the restored main window dimensions through the single-writer coordinator.
    pub fn set_window_geometry(&self, width: u32, height: u32) {
        let bus = self.bus.clone();
        self.tokio.spawn(async move {
            if let Err(err) = bus.set_window_geometry(width, height).await {
                tracing::warn!(
                    width,
                    height,
                    error = %err,
                    "failed to persist window geometry"
                );
            }
        });
    }

    /// Performs an on-demand egress IP lookup (via local proxy if kernel is running and mode != Direct).
    pub async fn lookup_exit_ip(&self) -> Result<ExitIpInfo, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.lookup_exit_ip().await })
            .await
    }

    /// Clears a manual pin (`fixed` override) on an automated proxy group and clears any persisted choice.
    pub fn unfix_proxy(&self, group: impl Into<String>) {
        let bus = self.bus.clone();
        let group = group.into();
        self.spawn_unit("unfix_proxy", async move { bus.unfix_proxy(group).await });
    }

    /// Clears a manual pin (`fixed` override) on an automated proxy group and awaits completion.
    pub async fn request_unfix_proxy(&self, group: impl Into<String>) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        let group = group.into();
        self.call_on_tokio(async move { bus.unfix_proxy(group).await })
            .await
    }

    /// Reorders registered profiles in `settings.toml` to match `ordered_ids`.
    pub fn reorder_profiles(&self, ordered_ids: Vec<String>) {
        let bus = self.bus.clone();
        self.spawn_unit("reorder_profiles", async move {
            bus.reorder_profiles(ordered_ids).await
        });
    }

    /// Reorders registered profiles in `settings.toml` on Tokio and awaits completion.
    pub async fn request_reorder_profiles(
        &self,
        ordered_ids: Vec<String>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.reorder_profiles(ordered_ids).await })
            .await
    }

    /// Clears the bounded `ActivitySlice::closed_connections` history ring buffer.
    pub fn clear_closed_connections(&self) {
        let bus = self.bus.clone();
        self.spawn_unit("clear_closed_connections", async move {
            bus.clear_closed_connections().await
        });
    }

    /// Resets session-scoped per-process and per-domain connection traffic statistics.
    pub fn reset_connection_stats(&self) {
        let bus = self.bus.clone();
        self.spawn_unit("reset_connection_stats", async move {
            bus.reset_connection_stats().await
        });
    }

    /// Atomically exports in-memory kernel logs as plain text (`[HH:MM:SS.mmm] [LEVEL] payload`).
    pub async fn export_logs_text(
        &self,
        output_path: impl Into<PathBuf>,
    ) -> Result<usize, CoreError> {
        self.export_logs_text_filtered(output_path, None, None)
            .await
    }

    /// Atomically exports sanitized in-memory kernel logs filtered by optional `min_level` (`>=`)
    /// and case-insensitive substring `query`.
    pub async fn export_logs_text_filtered(
        &self,
        output_path: impl Into<PathBuf>,
        min_level: Option<verve_core::kernel::LogLevel>,
        query: Option<String>,
    ) -> Result<usize, CoreError> {
        let bus = self.bus.clone();
        let output_path = output_path.into();
        self.call_on_tokio(async move {
            bus.export_logs_text_filtered(output_path, min_level, query)
                .await
        })
        .await
    }

    /// Validates, persists, and applies opt-in Mihomo external TCP controller settings.
    pub fn update_external_controller_settings(&self, config: ExternalControllerConfig) {
        let bus = self.bus.clone();
        self.spawn_unit("update_external_controller_settings", async move {
            bus.update_external_controller_settings(config).await
        });
    }

    /// Validates, persists, and applies opt-in external TCP controller settings on Tokio and awaits completion.
    pub async fn request_update_external_controller_settings(
        &self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_external_controller_settings(config).await })
            .await
    }

    /// Validates, persists, and synchronizes global OS hotkey bindings, returning per-action conflict info.
    pub async fn update_hotkeys(
        &self,
        hotkeys: HotkeysConfig,
    ) -> Result<HotkeySyncReport, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.update_hotkeys(hotkeys).await })
            .await
    }

    /// Persists `syncable.confirm_on_exit` in `settings.toml` and publishes `SettingsSlice`.
    pub fn set_confirm_on_exit(&self, enabled: bool) {
        let bus = self.bus.clone();
        self.spawn_unit("set_confirm_on_exit", async move {
            bus.set_confirm_on_exit(enabled).await
        });
    }

    /// Builds a sanitized in-memory diagnostic preview for user inspection prior to export.
    pub async fn build_diagnostic_preview(&self) -> Result<DiagnosticPreview, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.build_diagnostic_preview().await })
            .await
    }

    /// Atomically builds and writes a sanitized diagnostic `.zip` bundle to `output_path`.
    pub async fn export_diagnostic_bundle(
        &self,
        output_path: impl Into<PathBuf>,
    ) -> Result<(), CoreError> {
        let bus = self.bus.clone();
        let output_path = output_path.into();
        self.call_on_tokio(async move { bus.export_diagnostic_bundle(output_path).await })
            .await
    }

    /// Clears transient active connections and rules caches and hints the OS to trim the working set.
    pub fn trim_idle_memory(&self) {
        let bus = self.bus.clone();
        self.spawn_result(
            "trim_idle_memory",
            async move { bus.trim_idle_memory().await },
        );
    }

    /// Clears transient caches and hints the OS to trim the working set, awaiting the boolean result.
    pub async fn request_trim_idle_memory(&self) -> Result<bool, CoreError> {
        let bus = self.bus.clone();
        self.call_on_tokio(async move { bus.trim_idle_memory().await })
            .await
    }

    /// Gracefully shuts down the backend coordinator.
    pub async fn shutdown(&self) -> Result<(), CoreError> {
        self.bus.shutdown().await
    }

    #[track_caller]
    fn call_on_tokio<T, F>(
        &self,
        fut: F,
    ) -> impl Future<Output = Result<T, CoreError>> + Send + 'static
    where
        T: Send + 'static,
        F: Future<Output = Result<T, CoreError>> + Send + 'static,
    {
        let caller = std::panic::Location::caller();
        let handle = self.tokio.spawn(fut);
        async move {
            let result = handle.await.map_err(|err| {
                tracing::error!(
                    caller = %caller,
                    is_panic = err.is_panic(),
                    error = %err,
                    "coordinator command task failed"
                );
                CoreError::ChannelClosed
            })?;
            if let Err(ref err) = result {
                tracing::warn!(
                    caller = %caller,
                    error = %err,
                    "coordinator request failed"
                );
            }
            result
        }
    }

    fn spawn_unit<F>(&self, label: &'static str, fut: F)
    where
        F: Future<Output = Result<(), CoreError>> + Send + 'static,
    {
        self.spawn_result(label, fut);
    }

    fn spawn_result<T, F>(&self, label: &'static str, fut: F)
    where
        F: Future<Output = Result<T, CoreError>> + Send + 'static,
    {
        let err_tx = self.error_tx.clone();
        let toast_tx = self.toast_tx.clone();
        self.tokio.spawn(async move {
            if let Err(err) = fut.await {
                tracing::warn!(command = label, error = %err, "coordinator command failed");
                publish_error(&err_tx, &toast_tx, crate::i18n::localize_core_error(&err));
            }
        });
    }
}

/// Pushes an error into both ring-buffered channels, evicting the oldest entry when full.
fn publish_error(
    error_tx: &async_channel::Sender<String>,
    toast_tx: &async_channel::Sender<ToastNotification>,
    message: String,
) {
    let _ = error_tx.force_send(message.clone());
    let _ = toast_tx.force_send(ToastNotification {
        message,
        is_error: true,
        action: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(message: &str, is_error: bool) -> ToastNotification {
        ToastNotification {
            message: message.to_owned(),
            is_error,
            action: None,
        }
    }

    #[test]
    fn coalesce_toast_backlog_keeps_latest_unique_entries() {
        let backlog = vec![
            toast("old error", true),
            toast("tun failed", true),
            toast("sysproxy failed", true),
            toast("tun failed", true),
            toast("kernel crashed", true),
            toast("kernel crashed", true),
        ];
        assert_eq!(
            coalesce_toast_backlog(backlog),
            vec![
                toast("sysproxy failed", true),
                toast("tun failed", true),
                toast("kernel crashed", true),
            ]
        );
        assert_eq!(
            coalesce_toast_backlog(vec![toast("imported", false)]),
            vec![toast("imported", false)]
        );
        assert!(coalesce_toast_backlog(Vec::new()).is_empty());
    }

    #[test]
    fn notification_channels_evict_oldest_instead_of_dropping_latest() {
        let (tx, rx) = async_channel::bounded::<String>(2);
        let (toast_tx, toast_rx) = async_channel::bounded::<ToastNotification>(2);
        for msg in ["a", "b", "c"] {
            publish_error(&tx, &toast_tx, msg.to_owned());
        }
        assert_eq!(rx.try_recv().unwrap(), "b");
        assert_eq!(rx.try_recv().unwrap(), "c");
        assert_eq!(toast_rx.try_recv().unwrap().message, "b");
        assert_eq!(toast_rx.try_recv().unwrap().message, "c");
    }
}
