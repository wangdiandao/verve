//! Kernel-agnostic proxy domain model, [`ProxyKernel`] abstraction, and [`KernelSupervisor`].

mod model;
mod supervisor;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::time::Duration;

pub use model::{
    ClosedConnectionInfo, ConfigDiagnostic, ConnectionInfo, ControlEndpoint, DnsAnswer,
    DnsQueryResult, KernelCapabilities, KernelConfigReadback, KernelError, LogEntry, LogLevel,
    MemorySample, ProviderKind, ProxyDelayState, ProxyGroup, ProxyGroupKind, ProxyMode, ProxyNode,
    ProxyProviderInfo, ProxyTopology, RuleEntry, RuleProviderInfo, RuleSnapshot, ServiceErrorKind,
    TelemetryEvent, TelemetryKind, TelemetryStream, TrafficSample,
};
pub use supervisor::{
    DIRECT_PID_FILE_NAME, DaemonIpcSupervisor, DirectProcessSupervisor, KernelSupervisor,
    RemoteKernelStatus, RemoteServiceInfo, RemoteServicePolicy, ServiceIpcClient,
    StagedRuntimePaths,
};

/// Abstract control-plane contract implemented by concrete proxy kernel adapters.
pub trait ProxyKernel: Send + Sync + 'static {
    /// Returns the static capability flags supported by this kernel adapter.
    fn capabilities(&self) -> KernelCapabilities;

    /// Queries the running kernel's version string, if supported.
    fn fetch_version(&self) -> impl Future<Output = Result<Option<String>, KernelError>> + Send {
        async { Ok(None) }
    }

    /// Runs kernel-level configuration preflight validation on `path`.
    fn validate_config(
        &self,
        path: &Path,
    ) -> impl Future<Output = Result<(), Vec<ConfigDiagnostic>>> + Send;

    /// Hot-reloads the running kernel configuration from `path`.
    fn reload_config(&self, path: &Path) -> impl Future<Output = Result<(), KernelError>> + Send;

    /// Switches the running kernel's routing mode in place (for example via `PATCH /configs`)
    /// without dropping active connections.
    ///
    /// Kernels that do not override this method return `Ok(())` so mock/test kernels remain
    /// backward-compatible.
    fn set_mode(&self, mode: ProxyMode) -> impl Future<Output = Result<(), KernelError>> + Send {
        let _ = mode;
        async { Ok(()) }
    }

    /// Applies a partial runtime configuration in place (for example Mihomo's `PATCH /configs`)
    /// without reloading rules, proxies, or providers and without dropping active connections.
    ///
    /// `patch` is a JSON object whose keys use the kernel's configuration file names (for example
    /// `mixed-port`, `allow-lan`, `tun`). Kernels that do not override this method return
    /// [`KernelError::Unsupported`] so callers fall back to a full [`Self::reload_config`].
    fn patch_config(
        &self,
        patch: &serde_json::Value,
    ) -> impl Future<Output = Result<(), KernelError>> + Send {
        let _ = patch;
        async { Err(KernelError::Unsupported("patch_config")) }
    }

    /// Reads back live runtime configuration state from the running kernel (for example Mihomo's
    /// `GET /configs`), including TUN status, routing mode, mixed port, LAN access, and IPv6.
    ///
    /// Returns `Ok(None)` when the kernel cannot report live runtime configuration. Kernels that
    /// do not override this method return `Ok(None)`.
    fn fetch_config(
        &self,
    ) -> impl Future<Output = Result<Option<KernelConfigReadback>, KernelError>> + Send {
        async { Ok(None) }
    }

    /// Reports whether the running kernel actually has its TUN device up (for example Mihomo's
    /// `GET /configs` → `tun.enable`, which Mihomo resets to `false` when creating the device
    /// fails).
    ///
    /// Returns `Ok(None)` when the kernel cannot report live TUN state; callers then fall back to
    /// the configured intent. Defaults to reading [`KernelConfigReadback::tun_enabled`] from
    /// [`Self::fetch_config`].
    fn fetch_tun_active(&self) -> impl Future<Output = Result<Option<bool>, KernelError>> + Send {
        async { Ok(self.fetch_config().await?.map(|cfg| cfg.tun_enabled)) }
    }

    /// Fetches the current proxy group and outbound node topology.
    fn fetch_proxies(&self) -> impl Future<Output = Result<ProxyTopology, KernelError>> + Send;

    /// Fetches external proxy providers registered in the kernel.
    fn fetch_proxy_providers(
        &self,
    ) -> impl Future<Output = Result<Vec<ProxyProviderInfo>, KernelError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Runs a health check across all nodes of external proxy provider `name`.
    ///
    /// When `url` is empty or whitespace-only, adapters should omit the `url` query override so
    /// the provider's own configured `health-check.url` is respected.
    fn health_check_proxy_provider(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<(), KernelError>> + Send {
        let _ = (name, url, timeout);
        async { Ok(()) }
    }

    /// Selects outbound `name` inside selector group `group`.
    fn select_proxy(
        &self,
        group: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), KernelError>> + Send;

    /// Clears a manual pin (`fixed` override) on an automated proxy group.
    fn unfix_proxy(&self, group: &str) -> impl Future<Output = Result<(), KernelError>> + Send {
        let _ = group;
        async { Ok(()) }
    }

    /// Updates the optional Bearer secret used on subsequent controller IPC requests and streams.
    fn set_secret(&self, secret: Option<String>) {
        let _ = secret;
    }

    /// Updates the minimum severity requested by subsequently opened
    /// [`TelemetryKind::Logs`] streams so the live log view follows the configured kernel
    /// `log-level` instead of always subscribing at `debug` verbosity.
    fn set_log_level(&self, level: LogLevel) {
        let _ = level;
    }

    /// Updates the control-plane IPC endpoint used on subsequent controller requests and streams
    /// (for example when adopting an already-running kernel supervised by `verve-service`).
    fn set_endpoint(&self, endpoint: ControlEndpoint) {
        let _ = endpoint;
    }

    /// Measures round-trip latency (in milliseconds) of proxy `name` against `url`.
    fn test_delay(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<u16, KernelError>> + Send;

    /// Measures round-trip latencies (in milliseconds) for all reachable proxies in `group`
    /// against `url` (for example Mihomo's `GET /group/{group}/delay`), triggering immediate
    /// re-evaluation of automated groups (`URLTest`, `Fallback`, `Smart`).
    ///
    /// Kernels that do not override this method return [`KernelError::Unsupported`].
    fn test_group_delay(
        &self,
        group: &str,
        url: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<BTreeMap<String, u16>, KernelError>> + Send {
        let _ = (group, url, timeout);
        async { Err(KernelError::Unsupported("test_group_delay")) }
    }

    /// Fetches active routing rules and external rule provider summaries.
    fn fetch_rules(&self) -> impl Future<Output = Result<RuleSnapshot, KernelError>> + Send;

    /// Triggers an update of an external proxy or rule provider.
    fn update_provider(
        &self,
        kind: ProviderKind,
        name: &str,
    ) -> impl Future<Output = Result<(), KernelError>> + Send;

    /// Triggers an online GeoIP/GeoSite database refresh inside the running kernel.
    fn update_geodata(&self) -> impl Future<Output = Result<(), KernelError>> + Send {
        async { Ok(()) }
    }

    /// Resolves `name` for DNS record type `record_type` (for example `"A"`, `"AAAA"`, `"CNAME"`)
    /// through the running kernel's DNS resolver.
    fn query_dns(
        &self,
        name: &str,
        record_type: &str,
    ) -> impl Future<Output = Result<DnsQueryResult, KernelError>> + Send {
        let _ = (name, record_type);
        async { Err(KernelError::Unsupported("query_dns")) }
    }

    /// Clears the running kernel's FakeIP address mapping cache.
    fn flush_fakeip_cache(&self) -> impl Future<Output = Result<(), KernelError>> + Send {
        async { Ok(()) }
    }

    /// Clears the running kernel's DNS response cache.
    fn flush_dns_cache(&self) -> impl Future<Output = Result<(), KernelError>> + Send {
        async { Ok(()) }
    }

    /// Closes a specific connection by `id`, or all active connections when `None`.
    fn close_connection(
        &self,
        id: Option<&str>,
    ) -> impl Future<Output = Result<(), KernelError>> + Send;

    /// Opens a live telemetry stream for the requested [`TelemetryKind`].
    fn open_telemetry(
        &self,
        kind: TelemetryKind,
    ) -> impl Future<Output = Result<TelemetryStream, KernelError>> + Send;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn domain_types_serialize_and_round_trip() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "tokyo-01".into(),
            ProxyNode {
                name: "tokyo-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(42),
                delay_state: ProxyDelayState::Measured { delay_ms: 42 },
                delay_tested_at_unix_secs: Some(1_700_000_000),
                dialer_proxy: Some("Relay-HK".into()),
                alive: true,
            },
        );

        let topology = ProxyTopology {
            groups: vec![ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("tokyo-01".into()),
                fixed: None,
                all: vec!["tokyo-01".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
            }],
            nodes,
        };

        let json = serde_json::to_string(&topology).expect("topology serialization must succeed");
        let decoded: ProxyTopology =
            serde_json::from_str(&json).expect("topology deserialization must succeed");
        assert_eq!(decoded, topology);

        let event = TelemetryEvent::Connections {
            upload_total: 1024,
            download_total: 4096,
            connections: vec![ConnectionInfo {
                id: "conn-1".into(),
                host: "example.com".into(),
                destination_ip: Some("93.184.216.34".into()),
                destination_port: Some(443),
                source_ip: "127.0.0.1".into(),
                source_port: "51234".into(),
                process: "curl".into(),
                process_path: "/usr/bin/curl".into(),
                sniff_host: "example.com".into(),
                network: "tcp".into(),
                conn_type: "HTTP".into(),
                rule: "DOMAIN-SUFFIX".into(),
                rule_payload: "example.com".into(),
                chains: vec!["Proxy".into(), "tokyo-01".into()],
                upload_bytes: 512,
                download_bytes: 2048,
                upload_bps: 128,
                download_bps: 512,
                start_unix_ms: 1_700_000_000_000,
            }],
        };

        let event_json = serde_json::to_string(&event).expect("event serialization must succeed");
        let decoded_event: TelemetryEvent =
            serde_json::from_str(&event_json).expect("event deserialization must succeed");
        assert_eq!(decoded_event, event);

        if let TelemetryEvent::Connections { connections, .. } = decoded_event {
            let closed = ClosedConnectionInfo {
                info: connections[0].clone(),
                closed_unix_ms: 1_700_000_005_000,
            };
            let closed_json = serde_json::to_string(&closed).expect("closed serialization");
            let decoded_closed: ClosedConnectionInfo =
                serde_json::from_str(&closed_json).expect("closed deserialization");
            assert_eq!(decoded_closed, closed);
        }
    }

    #[test]
    fn control_endpoint_default_sanitizes_session_tag() {
        let endpoint = ControlEndpoint::default_for_session("dev session/1");
        let rendered = endpoint.as_str_lossy();
        assert!(rendered.contains("verve-mihomo-dev-session-1"));

        #[cfg(windows)]
        assert!(matches!(endpoint, ControlEndpoint::NamedPipe(_)));

        #[cfg(not(windows))]
        assert!(matches!(endpoint, ControlEndpoint::UnixSocket(_)));
    }

    #[test]
    fn group_test_url_falls_back_to_the_default() {
        let mut group = ProxyGroup {
            name: "Auto".into(),
            kind: ProxyGroupKind::UrlTest,
            now: None,
            fixed: None,
            all: Vec::new(),
            hidden: false,
            test_url: None,
        };
        assert_eq!(group.effective_test_url("http://default"), "http://default");
        group.test_url = Some("  ".into());
        assert_eq!(group.effective_test_url("http://default"), "http://default");
        group.test_url = Some(" https://cp.cloudflare.com/ ".into());
        assert_eq!(
            group.effective_test_url("http://default"),
            "https://cp.cloudflare.com/"
        );

        let legacy: ProxyGroup = serde_json::from_str(
            r#"{"name":"P","kind":"Select","now":null,"all":[],"hidden":false}"#,
        )
        .expect("snapshots without test_url still deserialize");
        assert_eq!(legacy.test_url, None);
    }

    #[test]
    fn smart_group_silent_log_config_readback_and_service_policy_round_trip() {
        assert!(LogLevel::Error < LogLevel::Silent);
        assert_eq!(
            serde_json::to_string(&LogLevel::Silent).unwrap(),
            "\"silent\""
        );
        assert_eq!(
            serde_json::from_str::<LogLevel>("\"silent\"").unwrap(),
            LogLevel::Silent
        );

        let smart = ProxyGroupKind::Smart;
        let smart_json = serde_json::to_string(&smart).unwrap();
        assert_eq!(
            serde_json::from_str::<ProxyGroupKind>(&smart_json).unwrap(),
            ProxyGroupKind::Smart
        );

        let readback = KernelConfigReadback {
            tun_enabled: true,
            mode: Some(ProxyMode::Rule),
            mixed_port: Some(7897),
            allow_lan: Some(false),
            ipv6: Some(true),
        };
        let rb_json = serde_json::to_string(&readback).unwrap();
        assert_eq!(
            serde_json::from_str::<KernelConfigReadback>(&rb_json).unwrap(),
            readback
        );
        assert_eq!(
            serde_json::from_str::<KernelConfigReadback>("{}").unwrap(),
            KernelConfigReadback::default()
        );

        let policy = RemoteServicePolicy {
            trusted_dirs: vec![std::path::PathBuf::from("/opt/verve")],
            pinned_sha256_count: 1,
            allow_sha256: vec!["abc123".into()],
            runtime_dir: Some(std::path::PathBuf::from("/var/run/verve")),
        };
        let info = RemoteServiceInfo {
            policy: Some(policy.clone()),
            ..RemoteServiceInfo::default()
        };
        assert_eq!(info.policy, Some(policy));
    }

    #[tokio::test]
    async fn default_proxy_kernel_methods_are_backwards_compatible() {
        struct MinimalKernel;

        impl ProxyKernel for MinimalKernel {
            fn capabilities(&self) -> KernelCapabilities {
                KernelCapabilities::default()
            }

            async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
                Ok(())
            }

            async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
                Ok(())
            }

            async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
                Ok(ProxyTopology::default())
            }

            async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
                Ok(())
            }

            async fn test_delay(
                &self,
                _name: &str,
                _url: &str,
                _timeout: Duration,
            ) -> Result<u16, KernelError> {
                Ok(1)
            }

            async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
                Ok(RuleSnapshot::default())
            }

            async fn update_provider(
                &self,
                _kind: ProviderKind,
                _name: &str,
            ) -> Result<(), KernelError> {
                Ok(())
            }

            async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
                Ok(())
            }

            async fn open_telemetry(
                &self,
                _kind: TelemetryKind,
            ) -> Result<TelemetryStream, KernelError> {
                Err(KernelError::Unsupported("open_telemetry"))
            }
        }

        let kernel = MinimalKernel;
        assert_eq!(kernel.fetch_config().await.unwrap(), None);
        assert_eq!(kernel.fetch_tun_active().await.unwrap(), None);
        assert!(matches!(
            kernel
                .test_group_delay("Auto", "https://example.com", Duration::from_secs(1))
                .await,
            Err(KernelError::Unsupported("test_group_delay"))
        ));
    }
}
