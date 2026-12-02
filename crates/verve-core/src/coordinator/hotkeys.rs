//! Global OS hotkey synchronization and triggered action dispatch.

use std::collections::BTreeMap;

use verve_config::HotkeysConfig;
use verve_kernel::{ProxyKernel, ProxyMode};
use verve_sys::{GlobalHotkeyManager, HotkeyAction, HotkeySpec, HotkeySyncReport};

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

    pub(super) async fn handle_hotkey_triggered(&mut self, action: HotkeyAction) {
        match action {
            HotkeyAction::ToggleWindow => {
                // Handled directly by the desktop shell (`verve-app`) subscribing to `os_events`.
            }
            HotkeyAction::ToggleSystemProxy => {
                let target = !self.sysproxy_applied;
                if let Err(err) = self.handle_set_system_proxy(target).await {
                    tracing::warn!(error = %err, target, "hotkey ToggleSystemProxy failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
            HotkeyAction::ToggleTun => {
                let target = !self.syncable.tun_enabled;
                if let Err(err) = self.handle_set_tun_enabled(target).await {
                    tracing::warn!(error = %err, target, "hotkey ToggleTun failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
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
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
            }
            HotkeyAction::RestartKernel => {
                if let Err(err) = self.handle_restart_kernel().await {
                    tracing::warn!(error = %err, "hotkey RestartKernel failed");
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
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
