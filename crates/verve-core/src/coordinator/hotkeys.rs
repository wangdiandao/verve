//! Global OS hotkey synchronization and triggered action dispatch.

use std::collections::BTreeMap;

use verve_config::HotkeysConfig;
use verve_kernel::{ProxyKernel, ProxyMode};
use verve_sys::{GlobalHotkeyManager, HotkeyAction, HotkeySpec, HotkeySyncReport};

use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{AppCoordinator, parse_proxy_mode};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn handle_update_hotkeys(
        &mut self,
        hotkeys: HotkeysConfig,
    ) -> Result<HotkeySyncReport, CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.hotkeys = hotkeys;
        candidate.normalize_and_validate()?;

        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.sync_hotkeys_with_os()
    }

    pub(super) fn sync_hotkeys_with_os(&mut self) -> Result<HotkeySyncReport, CoreError> {
        let report = self.sync_hotkeys_with_os_inner()?;
        self.publish_hotkey_registration_errors(&report.errors);
        Ok(report)
    }

    fn sync_hotkeys_with_os_inner(&mut self) -> Result<HotkeySyncReport, CoreError> {
        if !self.syncable.hotkeys.enabled {
            if let Some(ref mgr) = self.hotkey_manager {
                return Ok(mgr.sync_bindings(&BTreeMap::new())?);
            }
            return Ok(HotkeySyncReport::default());
        }

        let desired = parse_hotkeys_map(&self.syncable.hotkeys)?;
        if self.hotkey_manager.is_none() {
            let Some(ref bus) = self.os_events else {
                return Ok(HotkeySyncReport::default());
            };
            self.hotkey_manager = Some(GlobalHotkeyManager::new(bus.clone())?);
        }

        match self.hotkey_manager {
            Some(ref mgr) => Ok(mgr.sync_bindings(&desired)?),
            None => Ok(HotkeySyncReport::default()),
        }
    }

    fn publish_hotkey_registration_errors(&self, errors: &[verve_sys::HotkeyRegistrationError]) {
        if self
            .snapshots
            .snapshot()
            .settings
            .hotkey_registration_errors
            != errors
        {
            let errors = errors.to_vec();
            self.snapshots.publish_settings(|settings| {
                settings.hotkey_registration_errors = errors;
            });
        }
    }

    pub(super) async fn handle_hotkey_triggered(&mut self, action: HotkeyAction) {
        match action {
            HotkeyAction::ToggleWindow => {
                // Handled directly by the desktop shell (`verve-app`) subscribing to `os_events`.
            }
            HotkeyAction::ToggleSystemProxy => {
                let target = !self.sysproxy_applied;
                if let Err(err) = self.handle_set_system_proxy(target).await {
                    tracing::warn!(error = %err, target, "hotkey ToggleSystemProxy failed");
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                }
            }
            HotkeyAction::ToggleTun => {
                let target = !self.syncable.tun_enabled;
                if let Err(err) = self.handle_set_tun_enabled(target).await {
                    tracing::warn!(error = %err, target, "hotkey ToggleTun failed");
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                }
            }
            HotkeyAction::CycleProxyMode => {
                let next_mode = match parse_proxy_mode(&self.syncable.proxy_mode) {
                    ProxyMode::Rule => ProxyMode::Global,
                    ProxyMode::Global => ProxyMode::Direct,
                    ProxyMode::Direct => ProxyMode::Rule,
                };
                if let Err(err) = self.handle_set_proxy_mode(next_mode).await {
                    tracing::warn!(error = %err, ?next_mode, "hotkey CycleProxyMode failed");
                    self.snapshots.publish_runtime(|r| r.set_core_error(&err));
                }
            }
            HotkeyAction::RestartKernel => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Restart(None)).await;
            }
        }
    }
}

fn parse_hotkeys_map(cfg: &HotkeysConfig) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, CoreError> {
    let mut map = BTreeMap::new();
    for (action, raw) in [
        (HotkeyAction::ToggleWindow, cfg.toggle_window.as_deref()),
        (
            HotkeyAction::ToggleSystemProxy,
            cfg.toggle_system_proxy.as_deref(),
        ),
        (HotkeyAction::ToggleTun, cfg.toggle_tun.as_deref()),
        (
            HotkeyAction::CycleProxyMode,
            cfg.cycle_proxy_mode.as_deref(),
        ),
        (HotkeyAction::RestartKernel, cfg.restart_kernel.as_deref()),
    ] {
        if let Some(shortcut) = raw {
            let spec = HotkeySpec::parse(shortcut).map_err(|err| {
                CoreError::InvalidInput(format!("invalid hotkey for `{action}`: {err}"))
            })?;
            map.insert(action, spec);
        }
    }
    Ok(map)
}
