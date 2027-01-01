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

/// Outcome of one explicit probe, independent of the regular latency cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetProbeOutcome {
    /// The kernel measured the target through the selected node.
    Measured {
        /// Round-trip time in milliseconds.
        delay_ms: u16,
    },
    /// The kernel or caller deadline expired.
    Timeout,
    /// A transport or kernel error occurred. Raw error text may contain the URL.
    Failed,
    /// Another probe holds the diagnostic slot or all latency slots are occupied.
    Busy,
    /// The kernel is stopped or the requested node is not a known leaf.
    Unavailable,
    /// The original kernel, profile or node went away during the request.
    Stale,
}

/// Ephemeral reply to a custom target probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetProbeReport {
    /// Node requested by the caller.
    pub node: String,
    /// HTTP(S) origin without credentials, path, query or fragment.
    pub origin: String,
    /// Unix time when the result was determined.
    pub tested_at_unix_secs: i64,
    /// Result of this single attempt.
    pub outcome: TargetProbeOutcome,
}

/// HTTP(S) target whose path and query stay private in command diagnostics.
pub struct ProbeTarget(pub(crate) reqwest::Url);

impl std::fmt::Debug for ProbeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProbeTarget(<redacted>)")
    }
}

impl ProbeTarget {
    /// Validates an explicit URL before it enters the command queue.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let invalid = || CoreError::InvalidInput("invalid HTTP(S) probe target".into());
        let raw = raw.trim();
        if raw.len() > 2048
            || raw.contains(['\\', '#'])
            || raw.contains(char::is_whitespace)
            || raw.contains(char::is_control)
        {
            return Err(invalid());
        }
        let (_, rest) = raw.split_once("://").ok_or_else(invalid)?;
        let authority = rest.split(['/', '?']).next().ok_or_else(invalid)?;
        if authority.is_empty() || authority.contains('@') {
            return Err(invalid());
        }
        let url = reqwest::Url::parse(raw).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
            || url.as_str().len() > 2048
        {
            return Err(invalid());
        }
        Ok(Self(url))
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
    /// Checks a preset's endpoints under one deadline.
    ProbeService {
        /// Selected service.
        service: crate::service_probe::Service,
        /// Leaf node, or None for the system route.
        node: Option<String>,
        /// Budget for the entire batch.
        timeout: Duration,
        /// Closing the receiver cancels all requests.
        reply: oneshot::Sender<Result<crate::service_probe::Report, CoreError>>,
    },
    /// Diagnose one HTTP(S) request using the system network route.
    DiagnoseTarget {
        /// Validated URL for this attempt.
        target: ProbeTarget,
        /// Total time budget across all stages.
        timeout: Duration,
        /// Closing the receiver cancels the diagnosis.
        reply: oneshot::Sender<Result<crate::SystemProbeReport, CoreError>>,
    },
    /// Checks an explicit target without publishing a latency measurement.
    ProbeTarget {
        /// Leaf proxy name.
        node: String,
        /// Validated URL for this attempt.
        target: ProbeTarget,
        /// Caller deadline, bounded by the maximum latency timeout.
        timeout: Duration,
        /// Dropping the receiver cancels the request.
        reply: oneshot::Sender<Result<TargetProbeReport, CoreError>>,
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
    /// Checks a user-specified HTTP(S) target through a leaf proxy without changing
    /// Verve's regular delay cache. Mihomo may retain its own probe history.
    /// Invalid targets return [`CoreError::InvalidInput`]. Dropping the future cancels the request.
    pub async fn probe_target(
        &self,
        node: impl Into<String>,
        url: impl Into<String>,
        timeout: Duration,
    ) -> Result<TargetProbeReport, CoreError> {
        let target = ProbeTarget::parse(&url.into())?;
        self.call(|reply| {
            AppCommand::Proxy(ProxyCommand::ProbeTarget {
                node: node.into(),
                target,
                timeout,
                reply,
            })
        })
        .await
    }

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
