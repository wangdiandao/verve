//! Dynamic [`MihomoKernel`] wrapper supporting live `binary_path` updates without
//! reconstructing [`crate::AppCoordinator`] or dropping [`crate::TelemetryHub`] handles.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DnsQueryResult, KernelCapabilities, KernelConfigReadback,
    KernelError, LogLevel, ProviderKind, ProxyKernel, ProxyMode, ProxyProviderInfo, ProxyTopology,
    RuleSnapshot, TelemetryKind, TelemetryStream,
};
use verve_kernel_mihomo::{MihomoKernel, MihomoKernelConfig};

/// Wrapper around [`MihomoKernel`] whose preflight executable path can be updated dynamically
/// whenever `local.mihomo_binary_path` changes or a binary is installed after idle startup.
#[derive(Debug, Clone)]
pub struct DynamicMihomoKernel {
    inner: Arc<RwLock<MihomoKernel>>,
}

impl DynamicMihomoKernel {
    /// Creates a new [`DynamicMihomoKernel`] initialized with `config`.
    pub fn new(config: MihomoKernelConfig) -> Self {
        Self {
            inner: Arc::new(RwLock::new(MihomoKernel::new(config))),
        }
    }

    /// Returns a cloned snapshot of the current underlying [`MihomoKernel`].
    pub fn current(&self) -> MihomoKernel {
        self.inner.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Returns the currently configured Mihomo binary path used for `-t` preflight checks.
    pub fn binary_path(&self) -> PathBuf {
        self.inner
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .config()
            .binary_path
            .clone()
    }

    /// Dynamically updates the Mihomo binary path used for future `-t` preflight checks while
    /// preserving the active control endpoint, timeouts, and rotated Bearer secret.
    pub fn set_binary_path(&self, binary_path: PathBuf) {
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if guard.config().binary_path == binary_path {
            return;
        }
        let mut next_cfg = guard.config().clone();
        next_cfg.binary_path = binary_path;
        *guard = guard.reconfigured(next_cfg);
    }

    /// Dynamically updates the control-plane IPC endpoint while preserving binary path,
    /// timeouts, and rotated Bearer secret.
    pub fn set_endpoint(&self, endpoint: ControlEndpoint) {
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if guard.config().endpoint == endpoint {
            return;
        }
        let mut next_cfg = guard.config().clone();
        next_cfg.endpoint = endpoint;
        *guard = guard.reconfigured(next_cfg);
    }
}

impl ProxyKernel for DynamicMihomoKernel {
    fn capabilities(&self) -> KernelCapabilities {
        self.current().capabilities()
    }

    fn set_secret(&self, secret: Option<String>) {
        self.current().set_secret(secret);
    }

    fn set_log_level(&self, level: LogLevel) {
        self.current().set_log_level(level);
    }

    fn set_endpoint(&self, endpoint: ControlEndpoint) {
        DynamicMihomoKernel::set_endpoint(self, endpoint);
    }

    async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
        let kernel = self.current();
        ProxyKernel::fetch_version(&kernel).await
    }

    async fn validate_config(&self, path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        let kernel = self.current();
        kernel.validate_config(path).await
    }

    async fn reload_config(&self, path: &Path) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.reload_config(path).await
    }

    async fn set_mode(&self, mode: ProxyMode) -> Result<(), KernelError> {
        let kernel = self.current();
        ProxyKernel::set_mode(&kernel, mode).await
    }

    async fn patch_config(&self, patch: &serde_json::Value) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.patch_config(patch).await
    }

    async fn fetch_config(&self) -> Result<Option<KernelConfigReadback>, KernelError> {
        let kernel = self.current();
        kernel.fetch_config().await
    }

    async fn fetch_tun_active(&self) -> Result<Option<bool>, KernelError> {
        let kernel = self.current();
        kernel.fetch_tun_active().await
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        let kernel = self.current();
        kernel.fetch_proxies().await
    }

    async fn fetch_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, KernelError> {
        let kernel = self.current();
        kernel.fetch_proxy_providers().await
    }

    async fn health_check_proxy_provider(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.health_check_proxy_provider(name, url, timeout).await
    }

    async fn select_proxy(&self, group: &str, name: &str) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.select_proxy(group, name).await
    }

    async fn unfix_proxy(&self, group: &str) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.unfix_proxy(group).await
    }

    async fn test_delay(
        &self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<u16, KernelError> {
        let kernel = self.current();
        kernel.test_delay(name, url, timeout).await
    }

    async fn test_group_delay(
        &self,
        group: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<BTreeMap<String, u16>, KernelError> {
        let kernel = self.current();
        kernel.test_group_delay(group, url, timeout).await
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        let kernel = self.current();
        kernel.fetch_rules().await
    }

    async fn update_provider(&self, kind: ProviderKind, name: &str) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.update_provider(kind, name).await
    }

    async fn update_geodata(&self) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.update_geodata().await
    }

    async fn query_dns(
        &self,
        name: &str,
        record_type: &str,
    ) -> Result<DnsQueryResult, KernelError> {
        let kernel = self.current();
        kernel.query_dns(name, record_type).await
    }

    async fn flush_fakeip_cache(&self) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.flush_fakeip_cache().await
    }

    async fn flush_dns_cache(&self) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.flush_dns_cache().await
    }

    async fn close_connection(&self, id: Option<&str>) -> Result<(), KernelError> {
        let kernel = self.current();
        kernel.close_connection(id).await
    }

    async fn open_telemetry(&self, kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        let kernel = self.current();
        kernel.open_telemetry(kind).await
    }
}
