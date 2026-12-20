//! Proxy group selection, latency probing, and external provider commands.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use verve_kernel::{ProviderKind, ProxyProviderInfo, ProxyTopology};

use crate::commands::{AppCommand, BatchDelayResults, CommandBus};
use crate::error::CoreError;

/// Summary returned by [`CommandBus::update_all_providers`] after updating all external providers
/// of a [`ProviderKind`] with bounded concurrency.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProviderBatchUpdateReport {
    /// Number of providers that refreshed successfully.
    pub updated: usize,
    /// `(provider_name, error_message)` pairs for providers that failed to refresh.
    pub failed: Vec<(String, String)>,
}

impl ProviderBatchUpdateReport {
    /// Total number of providers attempted in this batch.
    #[must_use]
    pub fn total(&self) -> usize {
        self.updated + self.failed.len()
    }

    /// Returns `true` when every attempted provider succeeded.
    #[must_use]
    pub fn all_succeeded(&self) -> bool {
        self.failed.is_empty()
    }
}

/// Proxy selection, delay probing, and provider commands processed by [`crate::AppCoordinator`].
#[derive(Debug)]
pub enum ProxyCommand {
    /// Fetches live proxy topology from the kernel and updates `ProxiesSlice`.
    RefreshProxies {
        /// Optional reply channel receiving [`ProxyTopology`].
        reply: Option<oneshot::Sender<Result<ProxyTopology, CoreError>>>,
    },
    /// Switches the active member inside a proxy selector group and persists the choice.
    SelectProxy {
        /// Selector group name.
        group: String,
        /// Outbound proxy or sub-group name.
        node: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Clears a manual pin (`fixed` override) on an automated proxy group and removes any persisted selection.
    UnfixProxy {
        /// Automated proxy group name.
        group: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Tests round-trip latency of a proxy node, caches it in SQLite, and updates `ProxiesSlice`.
    TestDelay {
        /// Target proxy node name.
        node: String,
        /// Target probe URL.
        url: String,
        /// Probe timeout duration.
        timeout: Duration,
        /// Optional reply channel receiving measured delay in milliseconds.
        reply: Option<oneshot::Sender<Result<u16, CoreError>>>,
    },
    /// Concurrently tests latency of all leaf nodes inside `group`, caches successes, and publishes `ProxiesSlice`.
    TestGroupDelay {
        /// Target proxy group name.
        group: String,
        /// Target probe URL.
        url: String,
        /// Per-node probe timeout duration.
        timeout: Duration,
        /// Optional reply channel receiving node-to-delay results (`None` for timed out / failed probes).
        reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
    },
    /// Concurrently tests latency of all unique leaf nodes across all visible groups.
    TestAllGroupsDelay {
        /// Target probe URL.
        url: String,
        /// Per-node probe timeout duration.
        timeout: Duration,
        /// Optional reply channel receiving node-to-delay results (`None` for timed out / failed probes).
        reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
    },
    /// Updates a single external proxy or rule provider and refreshes its snapshot slice.
    UpdateProvider {
        /// Whether to update a proxy provider or rule provider.
        kind: ProviderKind,
        /// Provider name.
        name: String,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
    /// Updates all external providers of `kind` with bounded concurrency and refreshes their snapshot slice.
    UpdateAllProviders {
        /// Whether to update all proxy providers or all rule providers.
        kind: ProviderKind,
        /// Optional reply channel receiving the structured [`ProviderBatchUpdateReport`].
        reply: Option<oneshot::Sender<Result<ProviderBatchUpdateReport, CoreError>>>,
    },
    /// Fetches external proxy providers from the kernel and updates `ProxiesSlice::providers`.
    RefreshProxyProviders {
        /// Optional reply channel receiving the fetched [`ProxyProviderInfo`] list.
        reply: Option<oneshot::Sender<Result<Vec<ProxyProviderInfo>, CoreError>>>,
    },
    /// Runs a health check on external proxy provider `name` and refreshes proxy state.
    HealthCheckProxyProvider {
        /// External proxy provider name.
        name: String,
        /// Probe URL passed to the kernel health check endpoint.
        url: String,
        /// Probe timeout duration.
        timeout: Duration,
        /// Optional reply channel receiving completion status.
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    },
}

impl CommandBus {
    /// Refreshes proxy group and node topology from the kernel.
    pub async fn refresh_proxies(&self) -> Result<ProxyTopology, CoreError> {
        self.call(|reply| AppCommand::Proxy(ProxyCommand::RefreshProxies { reply: Some(reply) }))
            .await
    }

    /// Selects `node` in selector `group` and persists the selection for the active profile.
    pub async fn select_proxy(
        &self,
        group: impl Into<String>,
        node: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::SelectProxy {
                group: group.into(),
                node: node.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Clears a manual pin (`fixed` override) on an automated proxy group and clears any persisted choice.
    pub async fn unfix_proxy(&self, group: impl Into<String>) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::UnfixProxy {
                group: group.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Measures latency for `node` against `url`, caches it in SQLite, and updates `ProxiesSlice`.
    pub async fn test_delay(
        &self,
        node: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) -> Result<u16, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::TestDelay {
                node: node.into(),
                url: url.into(),
                timeout,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Concurrently probes latency of all leaf nodes inside `group`.
    pub async fn test_group_delay(
        &self,
        group: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) -> Result<BTreeMap<String, Option<u16>>, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::TestGroupDelay {
                group: group.into(),
                url: url.into(),
                timeout,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Concurrently probes latency of all unique leaf nodes across all visible proxy groups.
    pub async fn test_all_groups_delay(
        &self,
        url: impl Into<String>,
        timeout: Duration,
    ) -> Result<BTreeMap<String, Option<u16>>, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::TestAllGroupsDelay {
                url: url.into(),
                timeout,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates a single external proxy or rule provider and refreshes its snapshot slice.
    pub async fn update_provider(
        &self,
        kind: ProviderKind,
        name: impl Into<String>,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::UpdateProvider {
                kind,
                name: name.into(),
                reply: Some(reply),
            })
        })
        .await
    }

    /// Updates all external providers of `kind` with bounded concurrency and refreshes their snapshot slice.
    pub async fn update_all_providers(
        &self,
        kind: ProviderKind,
    ) -> Result<ProviderBatchUpdateReport, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::UpdateAllProviders {
                kind,
                reply: Some(reply),
            })
        })
        .await
    }

    /// Fetches external proxy providers from the kernel and updates `ProxiesSlice::providers`.
    pub async fn refresh_proxy_providers(&self) -> Result<Vec<ProxyProviderInfo>, CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::RefreshProxyProviders { reply: Some(reply) })
        })
        .await
    }

    /// Runs a health check across all nodes in external proxy provider `name`.
    pub async fn health_check_proxy_provider(
        &self,
        name: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) -> Result<(), CoreError> {
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::HealthCheckProxyProvider {
                name: name.into(),
                url: url.into(),
                timeout,
                reply: Some(reply),
            })
        })
        .await
    }
}
