//! OS proxy ownership, bypass policy and PAC commands.

use verve_config::SyncableConfig;
use verve_kernel::{KernelError, ProxyKernel};
use verve_sys::{SystemProxyBackend, SystemProxyState, resolve_sysproxy_bypass};

use crate::coordinator::AppCoordinator;
use crate::error::CoreError;

mod guard;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(in crate::coordinator) fn effective_bypass_list(&self) -> Vec<String> {
        resolve_sysproxy_bypass(
            &self.syncable.system_proxy_bypass,
            self.syncable.use_default_bypass,
        )
        .entries
    }

    /// Publishes the custom bypass entries the host OS proxy cannot express (and therefore
    /// ignores) so the UI can warn instead of letting them disappear silently.
    pub(super) fn publish_bypass_diagnostics(&self) {
        let dropped = dropped_custom_bypass(&self.syncable);
        if !dropped.is_empty() {
            tracing::warn!(
                ?dropped,
                "system proxy bypass entries are not supported by the OS proxy and are ignored"
            );
        }
        if self.snapshots.snapshot().runtime.sysproxy_bypass_dropped != dropped {
            self.snapshots.publish_runtime(|runtime| {
                runtime.sysproxy_bypass_dropped = dropped;
            });
        }
    }

    pub(in crate::coordinator) async fn handle_set_system_proxy(
        &mut self,
        enabled: bool,
    ) -> Result<(), CoreError> {
        self.resume_sysproxy_guard();
        let apply_res = if enabled {
            let _ = self.supervisor.refresh_running().await;
            if !self.supervisor.is_running() {
                return Err(CoreError::Kernel(KernelError::NotRunning));
            }
            self.apply_os_sysproxy_enabled().await
        } else {
            match self.disable_os_sysproxy().await {
                Ok(()) if self.local.system_proxy_pac_url.is_none() => {
                    self.clear_foreign_os_proxy_to_verve().await
                }
                Ok(()) => Ok(()),
                Err(err) => Err(err),
            }
        };

        // Always publish the OS read-back so a failed (or partially applied) change never leaves
        // the switch showing the requested intent.
        self.publish_sysproxy_readback().await;
        apply_res?;

        self.syncable.system_proxy_enabled = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.mark_exit_ip_stale();
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// When disabling, also turns off an OS proxy that still routes through Verve's port without a
    /// Verve takeover marker (for example set manually), so "off" is really off.
    async fn clear_foreign_os_proxy_to_verve(&mut self) -> Result<(), CoreError> {
        let manager = self.sysproxy_manager.clone();
        let port = self.syncable.mixed_port;
        tokio::task::spawn_blocking(move || {
            let backend = manager.backend();
            let state = backend.get_detailed()?;
            if os_proxy_routes_to_local_port(&state, port) {
                tracing::info!("turning off OS system proxy that still routes through Verve");
                backend.apply_detailed(&SystemProxyState {
                    enable: false,
                    ..state
                })?;
            }
            Ok::<(), verve_sys::SysError>(())
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        Ok(())
    }

    pub(super) async fn handle_system_proxy_pac(
        &mut self,
        url: Option<verve_config::PacUrl>,
    ) -> Result<(), CoreError> {
        if self.local.system_proxy_pac_url == url {
            return Ok(());
        }
        let mut candidate = self.local.clone();
        if self
            .config_manager
            .is_read_only(verve_config::SchemaDomain::Local)
        {
            return Err(CoreError::InvalidInput("local.toml is read-only".into()));
        }
        candidate.system_proxy_pac_url = url.clone();
        if self.sysproxy_applied {
            self.apply_proxy_target(url).await?;
        }
        let save = self
            .config_manager
            .save_local_checked(&candidate)
            .map_err(CoreError::from)
            .and_then(|outcome| match outcome {
                verve_config::SaveOutcome::Saved => Ok(()),
                verve_config::SaveOutcome::SkippedReadOnly => {
                    Err(CoreError::InvalidInput("local.toml is read-only".into()))
                }
            });
        if let Err(err) = save {
            if self.sysproxy_applied {
                let rollback = self
                    .apply_proxy_target(self.local.system_proxy_pac_url.clone())
                    .await;
                self.publish_sysproxy_readback().await;
                rollback?;
            }
            return Err(err);
        }
        self.local = candidate;
        self.snapshots
            .publish_settings(|settings| settings.local = self.local.clone());
        self.resume_sysproxy_guard();
        self.publish_sysproxy_readback().await;
        self.mark_exit_ip_stale();
        Ok(())
    }

    pub(in crate::coordinator) async fn handle_update_sysproxy_policy(
        &mut self,
        use_default_bypass: Option<bool>,
        sysproxy_guard_enabled: Option<bool>,
        sysproxy_guard_interval_secs: Option<u64>,
        auto_disable_sysproxy_on_tun: Option<bool>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        if let Some(v) = use_default_bypass {
            candidate.use_default_bypass = v;
        }
        if let Some(v) = sysproxy_guard_enabled {
            candidate.sysproxy_guard_enabled = v;
            self.resume_sysproxy_guard();
        }
        if let Some(v) = sysproxy_guard_interval_secs {
            candidate.sysproxy_guard_interval_secs = v;
        }
        if let Some(v) = auto_disable_sysproxy_on_tun {
            candidate.auto_disable_sysproxy_on_tun = v;
        }
        candidate.normalize_and_validate()?;

        let bypass_changed = candidate.use_default_bypass != self.syncable.use_default_bypass;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        self.publish_bypass_diagnostics();
        if bypass_changed && self.sysproxy_applied {
            self.apply_os_sysproxy_enabled().await?;
        }

        Ok(())
    }
}

/// Returns the bypass entries of `syncable` that the host OS proxy cannot express or fit within
/// the platform length limit (including extended defaults yielded due to long custom lists when
/// `use_default_bypass` is enabled).
pub(in crate::coordinator) fn dropped_custom_bypass(syncable: &SyncableConfig) -> Vec<String> {
    resolve_sysproxy_bypass(&syncable.system_proxy_bypass, syncable.use_default_bypass).dropped
}

/// Returns `true` when the OS proxy `state` actually routes traffic through a local listener on
/// `port` (manual proxy enabled on a loopback host, not overridden by an active PAC script).
fn os_proxy_routes_to_local_port(state: &SystemProxyState, port: u16) -> bool {
    if !state.enable || state.has_active_pac() || state.port != port {
        return false;
    }
    let host = state
        .host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_proxy_routes_to_local_port_requires_enabled_loopback_port_without_pac() {
        let ours = SystemProxyState {
            enable: true,
            host: "127.0.0.1".into(),
            port: 7897,
            ..Default::default()
        };
        assert!(os_proxy_routes_to_local_port(&ours, 7897));
        assert!(!os_proxy_routes_to_local_port(&ours, 7890));
        for host in ["localhost", "::1", "[::1]"] {
            let state = SystemProxyState {
                host: host.into(),
                ..ours.clone()
            };
            assert!(os_proxy_routes_to_local_port(&state, 7897), "{host}");
        }
        let disabled = SystemProxyState {
            enable: false,
            ..ours.clone()
        };
        assert!(!os_proxy_routes_to_local_port(&disabled, 7897));
        let foreign = SystemProxyState {
            host: "10.0.0.9".into(),
            ..ours.clone()
        };
        assert!(!os_proxy_routes_to_local_port(&foreign, 7897));
        let pac = SystemProxyState {
            auto_config_url: Some("http://corp/proxy.pac".into()),
            ..ours
        };
        assert!(!os_proxy_routes_to_local_port(&pac, 7897));
    }
}
