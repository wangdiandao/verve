//! Appearance, locale, startup, privileged service, hotkeys, and reset settings commands.

use tokio::sync::oneshot;
use verve_config::HotkeysConfig;
use verve_sys::HotkeySyncReport;

use crate::commands::{AppCommand, CommandBus, ServiceControlAction};
use crate::error::CoreError;
use crate::snapshot::ServiceStatus;

/// General application and desktop integration settings commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum SettingsCommand {
    /// Validates and persists UI `theme_mode` (`"light"`, `"dark"`, or `"system"`) in `settings.toml`.
    SetThemeMode {
        /// Target theme mode string.
        mode: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists optional Material 3 dynamic-color seed ARGB (`0xFFRRGGBB`) in `settings.toml`.
    SetThemeSeedColor {
        /// Optional seed ARGB color (`None` reverts to default).
        seed_argb: Option<u32>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Override normal system contrast on this machine.
    SetHighContrast {
        /// Whether to request high contrast.
        enabled: bool,
        /// Command result.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Restore just the four visual preferences.
    ResetAppearance {
        /// Command result.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates and persists machine-local UI `ui_density` (`"compact"`, `"standard"`, or
    /// `"comfortable"`) in `local.toml`.
    SetUiDensity {
        /// Target UI density string.
        density: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates and persists the machine-local preferred terminal proxy shell (`local.terminal_shell`)
    /// in `local.toml` (`None` resets to the platform default).
    SetTerminalShell {
        /// Optional canonical shell identifier (`"powershell"`, `"bash"`, `"zsh"`, `"fish"`,
        /// `"nushell"`, or `"cmd"`).
        shell: Option<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates and persists UI `locale` (`"zh-CN"` or `"en-US"`) in `settings.toml`.
    SetLocale {
        /// Target locale tag string.
        locale: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Toggles OS login auto-launch and persists `local.auto_launch`.
    SetAutoLaunch {
        /// Target auto-launch state.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Enables or disables privileged service mode in `local.toml` and syncs kernel supervision.
    SetServiceMode {
        /// Target service mode state.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Probes, installs, or uninstalls the privileged `verve-service` daemon.
    ServiceAction {
        /// Requested service control action.
        action: ServiceControlAction,
        /// Optional reply channel receiving the resulting [`ServiceStatus`].
        reply: Option<oneshot::Sender<Result<ServiceStatus, CoreError>>>,
    },
    /// Toggles silent tray startup (`local.silent_start`) and updates login auto-launch arguments.
    SetSilentStart {
        /// Target silent start state.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists automatic log file retention days (`0` disables auto-cleanup) and runs cleanup.
    SetLogRetentionDays {
        /// Retention period in days (`0..=365`).
        days: u32,
        /// Optional reply channel receiving the count of immediately deleted expired log files.
        reply: Option<oneshot::Sender<Result<usize, CoreError>>>,
    },
    /// Validates, persists, and synchronizes global OS hotkey bindings, returning per-action conflict info.
    UpdateHotkeys {
        /// Updated global hotkey configuration.
        hotkeys: HotkeysConfig,
        /// Optional reply channel receiving [`HotkeySyncReport`].
        reply: Option<oneshot::Sender<Result<HotkeySyncReport, CoreError>>>,
    },
    /// Persists `syncable.confirm_on_exit` in `settings.toml` and publishes `SettingsSlice`.
    SetConfirmOnExit {
        /// Whether quitting prompts for confirmation.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists `local.auto_check_updates` in `local.toml` and publishes `SettingsSlice`.
    SetAutoCheckUpdates {
        /// Whether Verve automatically checks for updates on startup.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists `local.skipped_update_version` in `local.toml` and publishes `SettingsSlice`.
    SetSkippedUpdateVersion {
        /// Optional semantic version (without leading `v`) to skip, or `None` to clear.
        version: Option<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists the restored main window dimensions (`local.window_width` / `local.window_height`)
    /// in `local.toml` through the single-writer coordinator.
    SetWindowGeometry {
        /// Restored window width in logical pixels (`> 0`).
        width: u32,
        /// Restored window height in logical pixels (`> 0`).
        height: u32,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Resets syncable settings to safe defaults (optionally preserving registered profiles).
    ResetDefaultSettings {
        /// When `true`, keeps registered `profiles` and `active_profile_id` while resetting settings.
        preserve_profiles: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
}

impl CommandBus {
    /// Validates and persists `syncable.theme_mode` (`"light"`, `"dark"`, or `"system"`).
    pub async fn set_theme_mode(&self, mode: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetThemeMode {
                mode: mode.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists optional Material 3 dynamic-color seed ARGB (`0xFFRRGGBB`) in `settings.toml`.
    pub async fn set_theme_seed_color(&self, seed_argb: Option<u32>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetThemeSeedColor {
                seed_argb,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Request higher contrast locally, or follow the OS.
    pub async fn set_high_contrast(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetHighContrast {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Reset theme, accent, density and contrast.
    pub async fn reset_appearance(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::ResetAppearance { reply: Some(reply) })
        })
        .await
    }

    /// Validates and persists `local.ui_density` (`"compact"`, `"standard"`, or `"comfortable"`).
    pub async fn set_ui_density(&self, density: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetUiDensity {
                density: density.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists `local.terminal_shell` (`None` restores the platform default).
    pub async fn set_terminal_shell(&self, shell: Option<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetTerminalShell {
                shell,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists `syncable.locale` (`"zh-CN"` or `"en-US"`).
    pub async fn set_locale(&self, locale: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetLocale {
                locale: locale.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Toggles OS login auto-launch and persists `local.auto_launch`.
    pub async fn set_auto_launch(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetAutoLaunch {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists `local.service_mode_enabled` and synchronizes kernel supervision mode.
    pub async fn set_service_mode(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetServiceMode {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Executes a `verve-service` lifecycle action and publishes updated `RuntimeSlice::service_status`.
    pub async fn service_action(
        &self,
        action: ServiceControlAction,
    ) -> Result<ServiceStatus, CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::ServiceAction {
                action,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Toggles silent startup (`local.silent_start`) and synchronizes auto-launch args.
    pub async fn set_silent_start(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetSilentStart {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates automatic log file retention days (`0` disables) and immediately prunes expired logs.
    pub async fn set_log_retention_days(&self, days: u32) -> Result<usize, CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetLogRetentionDays {
                days,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates, persists, and synchronizes global OS hotkey bindings, returning per-action conflict info.
    pub async fn update_hotkeys(
        &self,
        hotkeys: HotkeysConfig,
    ) -> Result<HotkeySyncReport, CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::UpdateHotkeys {
                hotkeys,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists `syncable.confirm_on_exit` in `settings.toml` and publishes `SettingsSlice`.
    pub async fn set_confirm_on_exit(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetConfirmOnExit {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists `local.auto_check_updates` in `local.toml` and publishes `SettingsSlice`.
    pub async fn set_auto_check_updates(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetAutoCheckUpdates {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists `local.skipped_update_version` in `local.toml` and publishes `SettingsSlice`.
    pub async fn set_skipped_update_version(
        &self,
        version: Option<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetSkippedUpdateVersion {
                version,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Persists the restored main window dimensions (`local.window_width` / `local.window_height`)
    /// in `local.toml`.
    pub async fn set_window_geometry(&self, width: u32, height: u32) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::SetWindowGeometry {
                width,
                height,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Resets syncable settings to defaults (preserving registered profiles when `preserve_profiles` is `true`).
    pub async fn reset_default_settings(&self, preserve_profiles: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Settings(SettingsCommand::ResetDefaultSettings {
                preserve_profiles,
                reply: Some(reply),
            })
        })
        .await
    }
}
