//! Kernel lifecycle, routing mode, system proxy, TUN, network, DNS, and external controller commands.

use std::path::PathBuf;

use tokio::sync::oneshot;
use verve_config::{DnsConfig, ExternalControllerConfig, SnifferMode, TunConfig};
use verve_kernel::{DnsQueryResult, ProxyMode};

use crate::commands::{AppCommand, CommandBus};
use crate::error::CoreError;

/// Kernel lifecycle and networking configuration commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum KernelCommand {
    /// Query Windows isolation, optionally changing one confirmed entry.
    #[cfg(windows)]
    UwpDiagnostics {
        /// The exact previously inspected container.
        change: Option<crate::uwp::Container>,
        /// On-demand result returned to the requesting sheet.
        reply: oneshot::Sender<Result<crate::uwp::Report, CoreError>>,
    },
    /// Probes privileged service status, auto-starts kernel if an active profile exists, and
    /// re-applies desired OS system proxy intent once ready.
    BootstrapRuntime {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Compiles (if needed) and starts the supervised proxy kernel process.
    StartKernel {
        /// Optional reply channel receiving the started kernel PID.
        reply: Option<oneshot::Sender<Result<u32, CoreError>>>,
    },
    /// Stops the supervised proxy kernel process.
    StopKernel {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Stops the kernel if running and starts it again cleanly.
    RestartKernel {
        /// Optional reply channel receiving the restarted kernel PID.
        reply: Option<oneshot::Sender<Result<u32, CoreError>>>,
    },
    /// Updates global routing mode in `settings.toml` and applies via fast `PATCH /configs` if running.
    SetProxyMode {
        /// Target routing mode.
        mode: ProxyMode,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Enables or disables OS system proxy takeover and persists `settings.toml`.
    SetSystemProxy {
        /// Target system proxy state.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Selects the local proxy target independently of the enabled switch.
    SetSystemProxyPac {
        /// None selects the fixed loopback proxy.
        url: Option<verve_config::PacUrl>,
        /// Completion after persistence and any live switch.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates system proxy bypass/guard/TUN-coexistence policies in `settings.toml`.
    UpdateSysproxyPolicy {
        /// Optional new value for `use_default_bypass`.
        use_default_bypass: Option<bool>,
        /// Optional new value for `sysproxy_guard_enabled`.
        sysproxy_guard_enabled: Option<bool>,
        /// Optional new value for `sysproxy_guard_interval_secs` (`5..=3600`).
        sysproxy_guard_interval_secs: Option<u64>,
        /// Optional new value for `auto_disable_sysproxy_on_tun`.
        auto_disable_sysproxy_on_tun: Option<bool>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Enables or disables TUN mode, recompiles `active.yaml`, and reloads/restarts kernel supervision.
    SetTunEnabled {
        /// Target TUN mode state.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates inbound network settings in `settings.toml`, re-applies system proxy, and reloads running kernel.
    UpdateNetworkSettings {
        /// Combined HTTP/SOCKS5 listening port (`mixed-port`, must be `> 0`).
        mixed_port: u16,
        /// Whether LAN clients are permitted (`allow-lan`).
        allow_lan: bool,
        /// Whether IPv6 resolution and forwarding are enabled.
        ipv6: bool,
        /// Host/CIDR patterns bypassed by the OS system proxy.
        system_proxy_bypass: Vec<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates TUN parameters in `settings.toml` and `tun_interface_name` in `local.toml`.
    UpdateTunSettings {
        /// Validated syncable TUN configuration.
        tun: TunConfig,
        /// Optional machine-local TUN interface device name (`local.toml`).
        tun_interface_name: Option<String>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates kernel behavior settings (`log_level`, `unified_delay`, `auto_close_connections`,
    /// default delay probe URL & timeout), reloading the running kernel if active.
    UpdateKernelSettings {
        /// Kernel log severity (`"debug"`, `"info"`, `"warning"`, or `"error"`).
        log_level: String,
        /// Whether Mihomo `unified-delay` is enabled.
        unified_delay: bool,
        /// Whether switching proxy nodes automatically closes active connections.
        auto_close_connections: bool,
        /// Default HTTP URL used for proxy latency probes.
        default_delay_test_url: String,
        /// Default latency probe timeout in milliseconds (`500..=30000`).
        default_delay_test_timeout_ms: u64,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Toggles Mihomo `tcp-concurrent` in `settings.toml`, hot-patching the running kernel via
    /// `PATCH /configs` when active.
    SetTcpConcurrent {
        /// Target `tcp-concurrent` boolean value.
        enabled: bool,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates the three-state domain sniffer policy (`auto`, `on`, or `off`), reloading the
    /// running kernel when active.
    SetSnifferMode {
        /// Target domain sniffer policy.
        mode: SnifferMode,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates Mihomo `find-process-mode` (`"strict"`, `"always"`, or `"off"`), reloading the
    /// running kernel when active.
    SetFindProcessMode {
        /// Target `find-process-mode` value.
        mode: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Persists an optional custom Mihomo binary path in `local.toml` and updates live preflight resolution.
    SetMihomoBinaryPath {
        /// Custom Mihomo executable path (`None` reverts to auto-discovery).
        binary_path: Option<PathBuf>,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates and persists DNS override settings (`form` or `yaml` mode) and reloads if active.
    UpdateDnsSettings {
        /// Updated syncable DNS override configuration.
        dns: DnsConfig,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Triggers a unified GeoIP/GeoSite/ASN database refresh (works even while stopped).
    UpdateGeoData {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates `syncable.geo_auto_update_interval_days` (`0` = off, `3`, `7`, `14`, or `30`).
    SetGeoAutoUpdateIntervalDays {
        /// Automatic GeoData check interval in days (`0` disables scheduled checks).
        days: u32,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Resolves a domain name through the running kernel's DNS resolver.
    QueryDns {
        /// Domain name to resolve.
        name: String,
        /// DNS resource record type (for example `"A"`, `"AAAA"`, `"CNAME"`).
        record_type: String,
        /// Optional reply channel receiving the structured DNS query result.
        reply: Option<oneshot::Sender<Result<DnsQueryResult, CoreError>>>,
    },
    /// Clears the running kernel's FakeIP address mapping cache.
    FlushFakeIpCache {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Clears the running kernel's DNS response cache.
    FlushDnsCache {
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Validates, persists, and applies opt-in Mihomo external TCP controller settings.
    UpdateExternalControllerSettings {
        /// Updated external controller configuration.
        config: ExternalControllerConfig,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
}

impl CommandBus {
    /// Runs async runtime bootstrap: probes `verve-service`, auto-starts kernel if an active profile
    /// is selected, and applies desired OS system proxy intent once ready.
    pub async fn bootstrap_runtime(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::BootstrapRuntime { reply: Some(reply) })
        })
        .await
    }

    /// Starts the supervised proxy kernel process and waits until its control plane responds.
    pub async fn start_kernel(&self) -> Result<u32, CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::StartKernel { reply: Some(reply) }))
            .await
    }

    /// Stops the supervised proxy kernel process.
    pub async fn stop_kernel(&self) -> Result<(), CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::StopKernel { reply: Some(reply) }))
            .await
    }

    /// Restarts the supervised proxy kernel process cleanly.
    pub async fn restart_kernel(&self) -> Result<u32, CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::RestartKernel { reply: Some(reply) }))
            .await
    }

    /// Switches global routing mode, persists `settings.toml`, and applies immediately via `PATCH /configs`.
    pub async fn set_proxy_mode(&self, mode: ProxyMode) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetProxyMode {
                mode,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Enables or disables OS system proxy takeover and persists `settings.toml`.
    pub async fn set_system_proxy(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetSystemProxy {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Select an external PAC, or return to the local fixed proxy with None.
    pub async fn set_system_proxy_pac(
        &self,
        url: Option<verve_config::PacUrl>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetSystemProxyPac {
                url,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates OS default bypass, System Proxy Guard, and TUN/sysproxy coexistence policies.
    pub async fn update_sysproxy_policy(
        &self,
        use_default_bypass: Option<bool>,
        sysproxy_guard_enabled: Option<bool>,
        sysproxy_guard_interval_secs: Option<u64>,
        auto_disable_sysproxy_on_tun: Option<bool>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateSysproxyPolicy {
                use_default_bypass,
                sysproxy_guard_enabled,
                sysproxy_guard_interval_secs,
                auto_disable_sysproxy_on_tun,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Enables or disables OS-aware default bypass merging for system proxy takeover.
    pub async fn set_use_default_bypass(&self, enabled: bool) -> Result<(), CoreError> {
        self.update_sysproxy_policy(Some(enabled), None, None, None)
            .await
    }

    /// Enables or disables the periodic System Proxy Guard and optionally updates its interval.
    pub async fn set_sysproxy_guard(
        &self,
        enabled: bool,
        interval_secs: Option<u64>,
    ) -> Result<(), CoreError> {
        self.update_sysproxy_policy(None, Some(enabled), interval_secs, None)
            .await
    }

    /// Enables or disables automatic system proxy deactivation when TUN mode turns on.
    pub async fn set_auto_disable_sysproxy_on_tun(&self, enabled: bool) -> Result<(), CoreError> {
        self.update_sysproxy_policy(None, None, None, Some(enabled))
            .await
    }

    /// Enables or disables TUN mode, recompiles `active.yaml`, and reloads/restarts supervision.
    pub async fn set_tun_enabled(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetTunEnabled {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists inbound network settings, re-applying system proxy and reloading kernel if active.
    pub async fn update_network_settings(
        &self,
        mixed_port: u16,
        allow_lan: bool,
        ipv6: bool,
        system_proxy_bypass: Vec<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateNetworkSettings {
                mixed_port,
                allow_lan,
                ipv6,
                system_proxy_bypass,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists TUN settings (`settings.toml`) and device name (`local.toml`), reloading if active.
    pub async fn update_tun_settings(
        &self,
        tun: TunConfig,
        tun_interface_name: Option<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateTunSettings {
                tun,
                tun_interface_name,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates kernel behavior settings (`log_level`, `unified_delay`, `auto_close_connections`,
    /// default delay probe URL and timeout) and hot-reloads the running kernel if active.
    pub async fn update_kernel_settings(
        &self,
        log_level: impl Into<String>,
        unified_delay: bool,
        auto_close_connections: bool,
        default_delay_test_url: impl Into<String>,
        default_delay_test_timeout_ms: u64,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateKernelSettings {
                log_level: log_level.into(),
                unified_delay,
                auto_close_connections,
                default_delay_test_url: default_delay_test_url.into(),
                default_delay_test_timeout_ms,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Toggles Mihomo `tcp-concurrent` and hot-patches the running kernel when active.
    pub async fn set_tcp_concurrent(&self, enabled: bool) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetTcpConcurrent {
                enabled,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates domain sniffing mode (`auto` / `on` / `off`) and reloads the running kernel if active.
    pub async fn set_sniffer_mode(&self, mode: SnifferMode) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetSnifferMode {
                mode,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates Mihomo `find-process-mode` (`strict` / `always` / `off`) and reloads the running kernel if active.
    pub async fn set_find_process_mode(&self, mode: impl Into<String>) -> Result<(), CoreError> {
        let mode = mode.into();
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetFindProcessMode {
                mode,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates `local.mihomo_binary_path` and refreshes the kernel preflight binary dynamically.
    pub async fn set_mihomo_binary_path(
        &self,
        binary_path: Option<PathBuf>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetMihomoBinaryPath {
                binary_path,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Validates and persists DNS override settings (`form` or `yaml` mode) and reloads if active.
    pub async fn update_dns_settings(&self, dns: DnsConfig) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateDnsSettings {
                dns,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Triggers a unified GeoIP/GeoSite/ASN database refresh (works even while stopped).
    pub async fn update_geodata(&self) -> Result<(), CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::UpdateGeoData { reply: Some(reply) }))
            .await
    }

    /// Updates `syncable.geo_auto_update_interval_days` (`0`, `3`, `7`, `14`, or `30`).
    pub async fn set_geo_auto_update_interval_days(&self, days: u32) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::SetGeoAutoUpdateIntervalDays {
                days,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Resolves `name` for DNS record type `record_type` through the running kernel's DNS resolver.
    pub async fn query_dns(
        &self,
        name: impl Into<String>,
        record_type: impl Into<String>,
    ) -> Result<DnsQueryResult, CoreError> {
        let name = name.into();
        let record_type = record_type.into();
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::QueryDns {
                name,
                record_type,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Clears the running kernel's FakeIP address mapping cache.
    pub async fn flush_fakeip_cache(&self) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::FlushFakeIpCache { reply: Some(reply) })
        })
        .await
    }

    /// Clears the running kernel's DNS response cache.
    pub async fn flush_dns_cache(&self) -> Result<(), CoreError> {
        self.call(|reply| AppCommand::Kernel(KernelCommand::FlushDnsCache { reply: Some(reply) }))
            .await
    }

    /// Validates, persists, and applies opt-in Mihomo external TCP controller settings.
    pub async fn update_external_controller_settings(
        &self,
        config: ExternalControllerConfig,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Kernel(KernelCommand::UpdateExternalControllerSettings {
                config,
                reply: Some(reply),
            })
        })
        .await
    }
}
