//! Routing mode (`PATCH /configs`), system proxy takeover + guard, OS wake/network recovery,
//! transactional network/TUN/DNS/kernel/external-controller settings, and service control.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use verve_compiler::CompileDiagnostic;
use verve_config::{DnsConfig, ExternalControllerConfig, TunConfig};
use verve_kernel::{KernelSupervisor, ProxyKernel, ProxyMode, ServiceIpcClient};
use verve_sync::sha256_hex;
use verve_sys::{SystemProxyBackend as _, collect_network_interfaces, effective_sysproxy_bypass};

use crate::commands::{KernelCommand, ServiceControlAction};
use crate::coordinator::lifecycle::precheck_mixed_port_available;
use crate::coordinator::{AppCoordinator, proxy_mode_to_str, send_reply};
use crate::error::CoreError;
use crate::snapshot::ServiceStatus;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_kernel_command(&mut self, command: KernelCommand) {
        match command {
            KernelCommand::BootstrapRuntime { reply } => {
                let res = self.handle_bootstrap_runtime().await;
                send_reply("bootstrap_runtime", reply, res);
            }
            KernelCommand::StartKernel { reply } => {
                let res = self.handle_start_kernel().await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("start_kernel", reply, res);
            }
            KernelCommand::StopKernel { reply } => {
                let res = self.handle_stop_kernel().await;
                send_reply("stop_kernel", reply, res);
            }
            KernelCommand::RestartKernel { reply } => {
                let res = self.handle_restart_kernel().await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("restart_kernel", reply, res);
            }
            KernelCommand::SetProxyMode { mode, reply } => {
                let res = self.handle_set_proxy_mode(mode).await;
                send_reply("set_proxy_mode", reply, res);
            }
            KernelCommand::SetSystemProxy { enabled, reply } => {
                let res = self.handle_set_system_proxy(enabled);
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("set_system_proxy", reply, res);
            }
            KernelCommand::UpdateSysproxyPolicy {
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
                reply,
            } => {
                let res = self.handle_update_sysproxy_policy(
                    use_default_bypass,
                    sysproxy_guard_enabled,
                    sysproxy_guard_interval_secs,
                    auto_disable_sysproxy_on_tun,
                );
                send_reply("update_sysproxy_policy", reply, res);
            }
            KernelCommand::SetTunEnabled { enabled, reply } => {
                let res = self.handle_set_tun_enabled(enabled).await;
                if let Err(ref err) = res {
                    let msg = err.to_string();
                    self.snapshots.publish_runtime(|r| r.last_error = Some(msg));
                }
                send_reply("set_tun_enabled", reply, res);
            }
            KernelCommand::UpdateNetworkSettings {
                mixed_port,
                allow_lan,
                ipv6,
                system_proxy_bypass,
                reply,
            } => {
                let res = self
                    .handle_update_network_settings(
                        mixed_port,
                        allow_lan,
                        ipv6,
                        system_proxy_bypass,
                    )
                    .await;
                send_reply("update_network_settings", reply, res);
            }
            KernelCommand::UpdateTunSettings {
                tun,
                tun_interface_name,
                reply,
            } => {
                let res = self
                    .handle_update_tun_settings(tun, tun_interface_name)
                    .await;
                send_reply("update_tun_settings", reply, res);
            }
            KernelCommand::UpdateKernelSettings {
                log_level,
                unified_delay,
                auto_close_connections,
                default_delay_test_url,
                default_delay_test_timeout_ms,
                reply,
            } => {
                let res = self
                    .handle_update_kernel_settings(
                        log_level,
                        unified_delay,
                        auto_close_connections,
                        default_delay_test_url,
                        default_delay_test_timeout_ms,
                    )
                    .await;
                send_reply("update_kernel_settings", reply, res);
            }
            KernelCommand::SetMihomoBinaryPath { binary_path, reply } => {
                let res = self.handle_set_mihomo_binary_path(binary_path);
                send_reply("set_mihomo_binary_path", reply, res);
            }
            KernelCommand::UpdateDnsSettings { dns, reply } => {
                let res = self.handle_update_dns_settings(dns).await;
                send_reply("update_dns_settings", reply, res);
            }
            KernelCommand::UpdateGeoData { reply } => {
                let res = self.handle_update_geodata().await;
                send_reply("update_geodata", reply, res);
            }
            KernelCommand::UpdateExternalControllerSettings { config, reply } => {
                let res = self
                    .handle_update_external_controller_settings(config)
                    .await;
                send_reply("update_external_controller_settings", reply, res);
            }
        }
    }
    pub(super) fn effective_bypass_list(&self) -> Vec<String> {
        effective_sysproxy_bypass(
            &self.syncable.system_proxy_bypass,
            self.syncable.use_default_bypass,
        )
    }

    /// Periodic System Proxy Guard check run from the coordinator watchdog tick.
    pub(super) fn check_sysproxy_guard_if_due(&mut self) {
        if !self.syncable.sysproxy_guard_enabled
            || !self.sysproxy_applied
            || !self.kernel_expected_running
            || !self.supervisor.is_running()
        {
            return;
        }

        let interval = self
            .config
            .sysproxy_guard_interval_override
            .unwrap_or_else(|| Duration::from_secs(self.syncable.sysproxy_guard_interval_secs));
        if self.last_sysproxy_guard_check.elapsed() < interval {
            return;
        }

        self.verify_sysproxy_guard_now();
    }

    /// Immediately verifies that host OS system proxy still matches Verve's takeover target and
    /// re-applies if another application overwrote or disabled it externally.
    pub(super) fn verify_sysproxy_guard_now(&mut self) {
        self.last_sysproxy_guard_check = Instant::now();
        if !self.sysproxy_applied {
            return;
        }

        match self.sysproxy_manager.backend().get_current() {
            Ok(current) => {
                let matches = current.enable
                    && current.host == "127.0.0.1"
                    && current.port == self.syncable.mixed_port;
                if !matches {
                    tracing::warn!(
                        current_enable = current.enable,
                        current_host = %current.host,
                        current_port = current.port,
                        desired_port = self.syncable.mixed_port,
                        "system proxy drift detected by guard; re-applying Verve takeover"
                    );
                    let bypass = self.effective_bypass_list();
                    if let Err(err) =
                        self.sysproxy_manager
                            .enable("127.0.0.1", self.syncable.mixed_port, &bypass)
                    {
                        tracing::warn!(
                            error = %err,
                            "system proxy guard failed to re-apply OS proxy"
                        );
                    }
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "system proxy guard failed to read OS proxy state");
            }
        }
    }

    /// Responds to `OsEvent::WakeUp` or `OsEvent::NetworkChanged` by checking kernel liveness,
    /// re-verifying System Proxy Guard if active, and asynchronously refreshing host netinfo.
    pub(super) async fn handle_os_wake_or_network_change(&mut self, reason: &'static str) {
        tracing::info!(reason, "handling OS power/network transition event");
        self.check_kernel_liveness().await;
        if self.kernel_expected_running
            && self.supervisor.is_running()
            && self.sysproxy_applied
            && self.syncable.sysproxy_guard_enabled
        {
            self.verify_sysproxy_guard_now();
        }
        tokio::task::spawn_blocking(move || {
            let interfaces = collect_network_interfaces();
            tracing::debug!(
                reason,
                interface_count = interfaces.len(),
                "refreshed host network interfaces after OS transition"
            );
        });
    }

    /// Switches global proxy mode via fast `PATCH /configs` (`<5ms`, zero connection drop!) while
    /// persisting `settings.toml` and keeping `active.yaml` on disk synchronized.
    pub(super) async fn handle_set_proxy_mode(&mut self, mode: ProxyMode) -> Result<(), CoreError> {
        let mode_str = proxy_mode_to_str(mode).to_owned();

        if self.supervisor.is_running() {
            self.kernel.set_mode(mode).await?;
        }

        self.syncable.proxy_mode = mode_str;
        self.config_manager.save_syncable(&self.syncable)?;

        self.snapshots.publish_runtime(|runtime| {
            runtime.proxy_mode = mode;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        // Keep compiled `active.yaml` aligned on disk for subsequent restarts without interrupting
        // active connections via `reload_config`.
        if let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self.compile_and_commit_profile(&active_id).await
        {
            tracing::warn!(
                profile_id = %active_id,
                error = %err,
                "failed to synchronize active.yaml after fast proxy mode switch"
            );
        }

        Ok(())
    }

    pub(super) fn handle_set_system_proxy(&mut self, enabled: bool) -> Result<(), CoreError> {
        if enabled {
            self.apply_os_sysproxy_enabled()?;
        } else {
            self.disable_os_sysproxy()?;
        }

        self.syncable.system_proxy_enabled = enabled;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    pub(super) fn handle_update_sysproxy_policy(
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

        if bypass_changed && self.sysproxy_applied {
            self.apply_os_sysproxy_enabled()?;
        }

        Ok(())
    }

    /// Transactional TUN toggle: compiles & reloads/restarts BEFORE persisting mutated state
    /// on disk and publishing UI snapshots, rolling back on failure.
    pub(super) async fn handle_set_tun_enabled(&mut self, enabled: bool) -> Result<(), CoreError> {
        let prev_syncable = self.syncable.clone();
        self.syncable.tun_enabled = enabled;

        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let local = self.config_manager.load_local()?;
            let want_service =
                local.service_mode_enabled && self.config.service_ipc_client.is_some();
            let is_service = matches!(self.supervisor, KernelSupervisor::Service(_));

            let _ = self.supervisor.refresh_running().await;
            let apply_res: Result<(), CoreError> = if self.supervisor.is_running() {
                if want_service != is_service {
                    match self.compile_and_commit_profile(&active_id).await {
                        Ok((_profile, _committed)) => {
                            self.stop_supervisor().await?;
                            self.kernel_expected_running = false;
                            self.remove_stale_unix_socket();
                            self.snapshots.publish_runtime(|runtime| {
                                runtime.kernel_running = false;
                                runtime.kernel_pid = None;
                                runtime.kernel_version = None;
                                runtime.kernel_started_at_unix_secs = None;
                            });
                            self.sync_supervisor_kind(local.service_mode_enabled);
                            self.handle_start_kernel().await.map(|_| ())
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    self.compile_reload_and_refresh_active(&active_id, None)
                        .await
                        .map(|_| ())
                }
            } else {
                self.sync_supervisor_kind(local.service_mode_enabled);
                self.compile_and_commit_profile(&active_id)
                    .await
                    .map(|_| ())
            };

            if let Err(err) = apply_res {
                self.syncable = prev_syncable;
                return Err(err);
            }
        }

        // Optional CVR coexistence policy: turn off OS system proxy when enabling TUN.
        if enabled && self.syncable.auto_disable_sysproxy_on_tun && self.sysproxy_applied {
            if let Err(err) = self.disable_os_sysproxy() {
                tracing::warn!(
                    error = %err,
                    "failed to auto-disable system proxy when enabling TUN"
                );
            } else {
                self.syncable.system_proxy_enabled = false;
            }
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_runtime(|runtime| {
            runtime.tun_enabled = self.syncable.tun_enabled;
            runtime.system_proxy_enabled = self.sysproxy_applied;
            runtime.last_error = None;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Transactional inbound network update with `mixed_port` conflict precheck and rollback.
    pub(super) async fn handle_update_network_settings(
        &mut self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.mixed_port = mixed_port;
        candidate.allow_lan = allow_lan;
        candidate.ipv6 = ipv6;
        candidate.system_proxy_bypass = system_proxy_bypass
            .into_iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();
        candidate.normalize_and_validate()?;

        let port_changed = candidate.mixed_port != self.syncable.mixed_port;
        if port_changed && self.config.precheck_mixed_port {
            precheck_mixed_port_available(candidate.mixed_port, candidate.allow_lan).await?;
        }

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.mixed_port = self.syncable.mixed_port;
        });

        if self.sysproxy_applied {
            self.apply_os_sysproxy_enabled()?;
        }

        Ok(())
    }

    /// Transactional TUN settings update: validates, reloads kernel (rolling back on error),
    /// and persists `settings.toml` + `local.toml` only on success.
    pub(super) async fn handle_update_tun_settings(
        &mut self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        let mut candidate_syncable = self.syncable.clone();
        candidate_syncable.tun = tun;
        candidate_syncable.normalize_and_validate()?;

        let mut candidate_local = self.local.clone();
        candidate_local.tun_interface_name = tun_interface_name;
        candidate_local.normalize_and_validate()?;

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate_syncable);
        let prev_local = std::mem::replace(&mut self.local, candidate_local);

        if self.syncable.tun_enabled
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            self.local = prev_local;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.config_manager.save_local(&self.local)?;

        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
            settings.local = self.local.clone();
        });

        Ok(())
    }

    /// Transactional kernel behavior settings update.
    pub(super) async fn handle_update_kernel_settings(
        &mut self,
        log_level: String,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: String,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.log_level = log_level;
        candidate.unified_delay = unified_delay;
        candidate.auto_close_connections = auto_close_connections;
        candidate.default_delay_test_url = default_delay_test_url;
        candidate.default_delay_test_timeout_ms = default_delay_test_timeout_ms;
        candidate.normalize_and_validate()?;

        let requires_reload = candidate.log_level != self.syncable.log_level
            || candidate.unified_delay != self.syncable.unified_delay;

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if requires_reload
            && self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Validates and persists `local.mihomo_binary_path`, updates the live preflight binary
    /// path dynamically, and publishes updated `SettingsSlice` and `RuntimeSlice`.
    pub(super) fn handle_set_mihomo_binary_path(
        &mut self,
        binary_path: Option<PathBuf>,
    ) -> Result<(), CoreError> {
        let normalized = match binary_path {
            Some(raw) => {
                let trimmed = match raw.to_str() {
                    Some(s) => PathBuf::from(s.trim()),
                    None => raw,
                };
                if trimmed.as_os_str().is_empty() {
                    None
                } else {
                    if !trimmed.exists() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path does not exist: {}",
                            trimmed.display()
                        )));
                    }
                    if !trimmed.is_file() {
                        return Err(CoreError::InvalidInput(format!(
                            "mihomo binary path is not a file: {}",
                            trimmed.display()
                        )));
                    }
                    Some(trimmed)
                }
            }
            None => None,
        };

        let mut candidate = self.local.clone();
        candidate.mihomo_binary_path = normalized;
        candidate.normalize_and_validate()?;

        self.local = candidate;
        self.config_manager.save_local(&self.local)?;

        // Clear any previous startup/override path when resetting to auto-detect so discovery
        // evaluates sibling sidecar and system PATH freshly.
        if self.local.mihomo_binary_path.is_none() {
            self.config.kernel_binary_path = None;
        }

        let resolution = self.resolve_kernel_binary_resolution();
        if let Some(resolved) = resolution.path() {
            self.notify_binary_path_updated(resolved);
        } else {
            self.notify_binary_path_updated(std::path::Path::new("mihomo"));
        }

        self.snapshots.publish_settings(|settings| {
            settings.local = self.local.clone();
        });
        self.snapshots.publish_runtime(|runtime| {
            runtime.kernel_binary = resolution;
        });
        Ok(())
    }

    /// Transactional DNS override settings update.
    pub(super) async fn handle_update_dns_settings(
        &mut self,
        dns: DnsConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.dns = dns;
        candidate.normalize_and_validate()?;

        if candidate.dns.enabled && candidate.dns.mode == "yaml" {
            let stripped = candidate
                .dns
                .raw_yaml
                .strip_prefix('\u{feff}')
                .unwrap_or(&candidate.dns.raw_yaml);
            let parsed: serde_json::Value = serde_yaml_ng::from_str(stripped).map_err(|err| {
                let loc = err.location();
                CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: loc.as_ref().map(serde_yaml_ng::Location::line),
                    column: loc.as_ref().map(serde_yaml_ng::Location::column),
                    message: format!("invalid DNS override YAML: {err}"),
                })
            })?;
            if !parsed.is_object() {
                return Err(CoreError::Compile(CompileDiagnostic {
                    stage: "dns-override".into(),
                    line: Some(1),
                    column: Some(1),
                    message: "DNS raw YAML override must be a YAML mapping".into(),
                }));
            }
        }

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
            && let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await
        {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    pub(super) async fn handle_update_geodata(&mut self) -> Result<(), CoreError> {
        self.kernel.update_geodata().await?;
        Ok(())
    }

    /// Transactional external TCP controller settings update.
    pub(super) async fn handle_update_external_controller_settings(
        &mut self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        let mut candidate = self.syncable.clone();
        candidate.external_controller = config;
        candidate.normalize_and_validate()?;

        let new_secret = (candidate.external_controller.enabled
            && !candidate.external_controller.secret.is_empty())
        .then(|| candidate.external_controller.secret.clone());

        let prev_syncable = std::mem::replace(&mut self.syncable, candidate);

        if self.supervisor.is_running()
            && let Some(active_id) = self.syncable.active_profile_id.clone()
        {
            if let Err(err) = self
                .compile_reload_and_refresh_active(&active_id, Some(new_secret))
                .await
            {
                self.syncable = prev_syncable;
                return Err(err);
            }
        } else {
            self.kernel.set_secret(new_secret);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    /// Probes, installs (with `--allow-sha256` pinning of the Mihomo binary!), or uninstalls
    /// the privileged `verve-service` daemon.
    pub(super) async fn handle_service_action(
        &mut self,
        action: ServiceControlAction,
    ) -> Result<ServiceStatus, CoreError> {
        match action {
            ServiceControlAction::CheckStatus => {}
            ServiceControlAction::Install => {
                let mut trusted_dirs = Vec::new();
                let mut allowed_sha256 = Vec::new();
                if let Some(bin) = self.resolve_kernel_binary() {
                    if let Some(parent) = bin.parent() {
                        trusted_dirs.push(parent.to_path_buf());
                    }
                    if bin.is_file() {
                        let bin_clone = bin.clone();
                        match tokio::task::spawn_blocking(move || {
                            std::fs::read(&bin_clone).map(|bytes| sha256_hex(&bytes))
                        })
                        .await
                        {
                            Ok(Ok(hash)) => allowed_sha256.push(hash),
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    path = %bin.display(),
                                    error = %err,
                                    "failed to compute SHA-256 of mihomo binary for service install"
                                );
                            }
                            Err(_) => {}
                        }
                    }
                }
                let root = self.config_manager.root_dir().to_path_buf();
                if !trusted_dirs.contains(&root) {
                    trusted_dirs.push(root);
                }
                self.service_control_backend
                    .install_service_with_options(&trusted_dirs, &allowed_sha256)
                    .await?;
            }
            ServiceControlAction::Uninstall => {
                self.service_control_backend.uninstall_service().await?;
            }
        }

        let status = probe_service_status(self.config.service_ipc_client.clone()).await;
        self.snapshots.publish_runtime(|runtime| {
            runtime.service_status = status.clone();
        });
        Ok(status)
    }
}

pub(super) async fn probe_service_status(
    client: Option<Arc<dyn ServiceIpcClient>>,
) -> ServiceStatus {
    match client {
        Some(client) => match client.query_remote_status().await {
            Ok(remote) => ServiceStatus::Available {
                running_pid: if remote.running { remote.pid } else { None },
            },
            Err(err) => ServiceStatus::Unavailable {
                reason: Some(err.to_string()),
            },
        },
        None => ServiceStatus::Unavailable {
            reason: Some("service IPC client is not configured".into()),
        },
    }
}
