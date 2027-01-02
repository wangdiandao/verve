//! Kernel command dispatch and cancellation of queued starts.

use verve_kernel::ProxyKernel;
#[cfg(windows)]
use verve_sys::SystemProxyBackend;

use crate::commands::KernelCommand;
use crate::coordinator::recovery::DeferredStart;
use crate::coordinator::{AppCoordinator, send_reply};
use crate::error::CoreError;

mod dns;
mod listeners;
mod mode;
mod probe;
mod receipt;
mod service;
mod settings;
mod sysproxy;
mod tun;
mod wake;

pub(super) use probe::probe_service_status_detailed;
pub(super) use receipt::ServiceReceipt;
pub(super) use sysproxy::dropped_custom_bypass;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_kernel_command(&mut self, command: KernelCommand) {
        match command {
            KernelCommand::BootstrapRuntime { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Bootstrap(reply))
                    .await;
            }
            KernelCommand::StartKernel { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Start(reply)).await;
            }
            KernelCommand::StopKernel { reply } => {
                self.reset_crash_recovery();
                self.cancel_deferred_starts();
                let res = self.handle_stop_kernel().await;
                send_reply("stop_kernel", reply, res);
            }
            KernelCommand::RestartKernel { reply } => {
                self.reset_crash_recovery();
                self.start_with_geo_gate(DeferredStart::Restart(reply))
                    .await;
            }
            KernelCommand::SetProxyMode { mode, reply } => {
                let res = self.handle_set_proxy_mode(mode).await;
                send_reply("set_proxy_mode", reply, res);
            }
            KernelCommand::SetSystemProxy { enabled, reply } => {
                let res = self.handle_set_system_proxy(enabled).await;
                if let Err(ref err) = res {
                    self.snapshots.publish_runtime(|r| r.set_core_error(err));
                }
                send_reply("set_system_proxy", reply, res);
            }
            #[cfg(windows)]
            KernelCommand::UwpDiagnostics { change, reply } => {
                let manager = self.sysproxy_manager.clone();
                let snapshot = self.snapshots.snapshot();
                let runtime = &snapshot.runtime;
                let (port, running, tun) = (
                    runtime.mixed_port,
                    runtime.kernel_running,
                    runtime.tun_enabled,
                );
                tokio::task::spawn_blocking(move || {
                    if !reply.is_closed() {
                        let report = crate::uwp::diagnose(
                            || manager.backend().get_detailed(),
                            port,
                            running,
                            tun,
                            change,
                        );
                        let _ = reply.send(report);
                    }
                });
            }
            KernelCommand::SetSystemProxyPac { url, reply } => {
                let res = self.handle_system_proxy_pac(url).await;
                send_reply("set_system_proxy_pac", reply, res);
            }
            KernelCommand::UpdateSysproxyPolicy {
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
                reply,
            } => {
                let res = self
                    .handle_update_sysproxy_policy(
                        use_default_bypass,
                        sysproxy_guard_enabled,
                        sysproxy_guard_interval_secs,
                        auto_disable_sysproxy_on_tun,
                    )
                    .await;
                send_reply("update_sysproxy_policy", reply, res);
            }
            KernelCommand::SetTunEnabled { enabled, reply } => {
                let res = self.handle_set_tun_enabled(enabled).await;
                if let Err(ref err) = res
                    && !matches!(err, CoreError::TunUnavailable(_))
                {
                    self.snapshots.publish_runtime(|r| r.set_core_error(err));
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
            KernelCommand::SetTcpConcurrent { enabled, reply } => {
                let res = self.handle_set_tcp_concurrent(enabled).await;
                send_reply("set_tcp_concurrent", reply, res);
            }
            KernelCommand::SetSnifferMode { mode, reply } => {
                let res = self.handle_set_sniffer_mode(mode).await;
                send_reply("set_sniffer_mode", reply, res);
            }
            KernelCommand::SetFindProcessMode { mode, reply } => {
                let res = self.handle_set_find_process_mode(mode).await;
                send_reply("set_find_process_mode", reply, res);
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
                self.spawn_unified_geo_update(false, reply);
            }
            KernelCommand::SetGeoAutoUpdateIntervalDays { days, reply } => {
                let res = self.handle_set_geo_auto_update_interval_days(days);
                send_reply("set_geo_auto_update_interval_days", reply, res);
            }
            KernelCommand::QueryDns {
                name,
                record_type,
                reply,
            } => {
                self.handle_query_dns(name, record_type, reply);
            }
            KernelCommand::FlushFakeIpCache { reply } => {
                self.handle_flush_fakeip_cache(reply);
            }
            KernelCommand::FlushDnsCache { reply } => {
                self.handle_flush_dns_cache(reply);
            }
            KernelCommand::UpdateExternalControllerSettings { config, reply } => {
                let res = self
                    .handle_update_external_controller_settings(config)
                    .await;
                send_reply("update_external_controller_settings", reply, res);
            }
        }
    }

    /// Fails every start that was waiting for the geo database download (the user stopped the
    /// kernel in the meantime).
    fn cancel_deferred_starts(&mut self) {
        for action in std::mem::take(&mut self.deferred_starts) {
            let cancelled = || CoreError::InvalidInput("kernel start cancelled by stop".into());
            match action {
                DeferredStart::Start(reply) | DeferredStart::Restart(reply) => {
                    send_reply("start_kernel", reply, Err(cancelled()));
                }
                DeferredStart::Bootstrap(reply) => {
                    send_reply("bootstrap_runtime", reply, Err(cancelled()));
                }
            }
        }
    }
}
