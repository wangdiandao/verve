//! User preferences, appearance persistence and login behavior.

use std::sync::Arc;

use verve_config::{ConfigError, SyncableConfig};
use verve_kernel::ProxyKernel;
use verve_sys::AutoLaunchBackend;

use crate::commands::SettingsCommand;
use crate::coordinator::builder::default_auto_launch_backend;
use crate::coordinator::{AppCoordinator, send_reply};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(in crate::coordinator) async fn dispatch_settings_command(
        &mut self,
        command: SettingsCommand,
    ) {
        match command {
            SettingsCommand::SetThemeMode { mode, reply } => {
                let res = self.handle_set_theme_mode(mode);
                send_reply("set_theme_mode", reply, res);
            }
            SettingsCommand::SetThemeSeedColor { seed_argb, reply } => {
                let res = self.handle_set_theme_seed_color(seed_argb);
                send_reply("set_theme_seed_color", reply, res);
            }
            SettingsCommand::SetHighContrast { enabled, reply } => {
                let mut local = self.local.clone();
                local.high_contrast = enabled;
                send_reply(
                    "set_high_contrast",
                    reply,
                    self.save_appearance(local, None),
                );
            }
            SettingsCommand::ResetAppearance { reply } => {
                let mut local = self.local.clone();
                local.high_contrast = false;
                local.ui_density = verve_config::LocalMachineConfig::default().ui_density;
                let mut sync = self.syncable.clone();
                sync.theme_mode = SyncableConfig::default().theme_mode;
                sync.theme_seed_color = None;
                let changed = sync.theme_mode != self.syncable.theme_mode
                    || self.syncable.theme_seed_color.is_some();
                send_reply(
                    "reset_appearance",
                    reply,
                    self.save_appearance(local, changed.then_some(sync)),
                );
            }
            SettingsCommand::SetUiDensity { density, reply } => {
                let res = self.handle_set_ui_density(density);
                send_reply("set_ui_density", reply, res);
            }
            SettingsCommand::SetTerminalShell { shell, reply } => {
                let res = self.handle_set_terminal_shell(shell);
                send_reply("set_terminal_shell", reply, res);
            }
            SettingsCommand::SetLocale { locale, reply } => {
                let res = self.handle_set_locale(locale);
                send_reply("set_locale", reply, res);
            }
            SettingsCommand::SetAutoLaunch { enabled, reply } => {
                let res = self.handle_set_auto_launch(enabled);
                send_reply("set_auto_launch", reply, res);
            }
            SettingsCommand::SetServiceMode { enabled, reply } => {
                let res = self.handle_set_service_mode(enabled).await;
                send_reply("set_service_mode", reply, res);
            }
            SettingsCommand::ServiceAction { action, reply } => {
                self.dispatch_service_action(action, reply).await;
            }
            SettingsCommand::SetSilentStart { enabled, reply } => {
                let res = self.handle_set_silent_start(enabled);
                send_reply("set_silent_start", reply, res);
            }
            SettingsCommand::SetLogRetentionDays { days, reply } => {
                let res = self.handle_set_log_retention_days(days).await;
                send_reply("set_log_retention_days", reply, res);
            }
            SettingsCommand::UpdateHotkeys { hotkeys, reply } => {
                let res = self.handle_update_hotkeys(hotkeys);
                send_reply("update_hotkeys", reply, res);
            }
            SettingsCommand::SetConfirmOnExit { enabled, reply } => {
                let res = self.handle_set_confirm_on_exit(enabled);
                send_reply("set_confirm_on_exit", reply, res);
            }
            SettingsCommand::SetAutoCheckUpdates { enabled, reply } => {
                let res = self.handle_set_auto_check_updates(enabled);
                send_reply("set_auto_check_updates", reply, res);
            }
            SettingsCommand::SetSkippedUpdateVersion { version, reply } => {
                let res = self.handle_set_skipped_update_version(version);
                send_reply("set_skipped_update_version", reply, res);
            }
            SettingsCommand::SetWindowGeometry {
                width,
                height,
                reply,
            } => {
                let res = self.handle_set_window_geometry(width, height);
                send_reply("set_window_geometry", reply, res);
            }
            SettingsCommand::ResetDefaultSettings {
                preserve_profiles,
                reply,
            } => {
                let res = self.handle_reset_default_settings(preserve_profiles).await;
                send_reply("reset_default_settings", reply, res);
            }
        }
    }

    pub(in crate::coordinator) fn handle_set_theme_mode(
        &mut self,
        mode: String,
    ) -> Result<(), CoreError> {
        let normalized = mode.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "light" | "dark" | "system" => {}
            _ => {
                return Err(CoreError::Config(ConfigError::InvalidField {
                    field: "theme_mode",
                    value: mode,
                    reason: "expected one of \"light\", \"dark\", or \"system\"".into(),
                }));
            }
        }

        let mut sync = self.syncable.clone();
        sync.theme_mode = normalized;
        self.save_appearance(self.local.clone(), Some(sync))
    }

    pub(in crate::coordinator) fn handle_set_theme_seed_color(
        &mut self,
        seed_argb: Option<u32>,
    ) -> Result<(), CoreError> {
        let mut sync = self.syncable.clone();
        sync.theme_seed_color = seed_argb;
        self.save_appearance(self.local.clone(), Some(sync))
    }

    pub(in crate::coordinator) fn handle_set_locale(
        &mut self,
        locale: String,
    ) -> Result<(), CoreError> {
        let normalized = verve_config::normalize_locale(&locale)?;
        self.syncable.locale = normalized;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn login_backend(&mut self) -> Result<Arc<dyn AutoLaunchBackend>, CoreError> {
        if self.has_custom_auto_launch_backend
            && let Some(backend) = &self.auto_launch_backend
        {
            return Ok(Arc::clone(backend));
        }
        let backend = default_auto_launch_backend(self.local.silent_start)?;
        self.auto_launch_backend = Some(Arc::clone(&backend));
        Ok(backend)
    }

    fn handle_set_auto_launch(&mut self, enabled: bool) -> Result<(), CoreError> {
        let backend = self.login_backend()?;
        backend.set_enabled(enabled)?;

        self.local.auto_launch = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_silent_start(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.silent_start = enabled;
        self.config_manager.save_local(&self.local)?;

        if self.local.auto_launch {
            let backend = self.login_backend()?;
            if backend.is_disabled_by_os()? {
                tracing::info!(
                    "auto-launch is disabled in OS Task Manager (StartupApproved); skipping Run entry refresh on silent_start toggle"
                );
            } else {
                backend.set_enabled(true)?;
            }
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_confirm_on_exit(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.syncable.confirm_on_exit = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn handle_set_auto_check_updates(&mut self, enabled: bool) -> Result<(), CoreError> {
        self.local.auto_check_updates = enabled;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_ui_density(&mut self, density: String) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.ui_density = density;
        candidate.normalize_and_validate()?;
        self.save_appearance(candidate, None)
    }

    fn save_appearance(
        &mut self,
        local: verve_config::LocalMachineConfig,
        sync: Option<SyncableConfig>,
    ) -> Result<(), CoreError> {
        use verve_config::{SaveOutcome, SchemaDomain};
        let changed = local.ui_density != self.local.ui_density
            || local.high_contrast != self.local.high_contrast;
        let save_local = |value: &verve_config::LocalMachineConfig| match self
            .config_manager
            .save_local_checked(value)?
        {
            SaveOutcome::Saved => Ok(()),
            SaveOutcome::SkippedReadOnly => {
                Err(CoreError::InvalidInput("local.toml is read-only".into()))
            }
        };
        if sync.is_some() && self.config_manager.is_read_only(SchemaDomain::Syncable) {
            return Err(CoreError::InvalidInput("settings.toml is read-only".into()));
        }
        if changed {
            save_local(&local)?;
        }
        if let Some(sync) = sync {
            if let Err(error) = self.config_manager.save_syncable(&sync) {
                if changed {
                    save_local(&self.local)?;
                }
                return Err(error.into());
            }
            self.syncable = sync;
        }
        self.local = local;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    fn handle_set_terminal_shell(&mut self, shell: Option<String>) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.terminal_shell = shell;
        candidate.normalize_and_validate()?;
        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_skipped_update_version(
        &mut self,
        version: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.local.clone();
        candidate.skipped_update_version = version;
        candidate.normalize_and_validate()?;
        self.local = candidate;
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    fn handle_set_window_geometry(&mut self, width: u32, height: u32) -> Result<(), CoreError> {
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidInput(
                "window width and height must be greater than 0".into(),
            ));
        }
        if self.local.window_width == Some(width) && self.local.window_height == Some(height) {
            return Ok(());
        }
        self.local.window_width = Some(width);
        self.local.window_height = Some(height);
        self.config_manager.save_local(&self.local)?;
        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        Ok(())
    }

    async fn handle_reset_default_settings(
        &mut self,
        preserve_profiles: bool,
    ) -> Result<(), CoreError> {
        let mut next = SyncableConfig::default();
        if preserve_profiles {
            next.profiles = self.syncable.profiles.clone();
            next.active_profile_id = self.syncable.active_profile_id.clone();
            next.profile_web_page_urls = self.syncable.profile_web_page_urls.clone();
        } else {
            let old_profiles = self.syncable.profiles.clone();
            for entry in &old_profiles {
                let _ = self.config_manager.remove_profile_files(entry);
                let _ = self.state_store.remove_profile_metadata(&entry.id);
            }
            if self.supervisor.is_running() {
                let _ = self.handle_stop_kernel().await;
            }
        }

        if self.sysproxy_applied || self.sysproxy_manager.marker_path().exists() {
            let _ = self.disable_os_sysproxy().await;
        }

        self.config_manager.save_syncable(&next)?;
        self.apply_restored_syncable(next).await
    }
}
