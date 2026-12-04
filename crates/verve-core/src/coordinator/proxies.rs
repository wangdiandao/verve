//! Proxy topology, selection persistence, non-blocking delay testing, and external providers.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use tokio::sync::oneshot;
use verve_kernel::{ProviderKind, ProxyKernel, ProxyProviderInfo, ProxyTopology};

use crate::commands::{BatchDelayResults, ProxyCommand};
use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs, send_reply};
use crate::error::CoreError;

const MAX_CONCURRENT_DELAY_TESTS: usize = 8;

/// Sentinel stored in SQLite `delay_cache` when a node times out during a latency probe so
/// `overlay_cached_delays` never resurrects stale latency values across refreshes or restarts.
const CLEARED_DELAY_SENTINEL: u16 = 0;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn dispatch_proxy_command(&mut self, command: ProxyCommand) {
        match command {
            ProxyCommand::RefreshProxies { reply } => {
                let res = self.refresh_proxies_internal().await;
                send_reply("refresh_proxies", reply, res);
            }
            ProxyCommand::SelectProxy { group, node, reply } => {
                let res = self.handle_select_proxy(&group, &node).await;
                send_reply("select_proxy", reply, res);
            }
            ProxyCommand::UnfixProxy { group, reply } => {
                let res = self.handle_unfix_proxy(&group).await;
                send_reply("unfix_proxy", reply, res);
            }
            ProxyCommand::TestDelay {
                node,
                url,
                timeout,
                reply,
            } => {
                let res = self.handle_test_delay(&node, &url, timeout).await;
                send_reply("test_delay", reply, res);
            }
            ProxyCommand::TestGroupDelay {
                group,
                url,
                timeout,
                reply,
            } => {
                self.spawn_test_group_delay(group, url, timeout, reply);
            }
            ProxyCommand::TestAllGroupsDelay {
                url,
                timeout,
                reply,
            } => {
                self.spawn_test_all_groups_delay(url, timeout, reply);
            }
            ProxyCommand::UpdateProvider { kind, name, reply } => {
                let res = self.handle_update_provider(kind, &name).await;
                send_reply("update_provider", reply, res);
            }
            ProxyCommand::UpdateAllProviders { kind, reply } => {
                let res = self.handle_update_all_providers(kind).await;
                send_reply("update_all_providers", reply, res);
            }
            ProxyCommand::RefreshProxyProviders { reply } => {
                let res = self.handle_refresh_proxy_providers().await;
                send_reply("refresh_proxy_providers", reply, res);
            }
            ProxyCommand::HealthCheckProxyProvider {
                name,
                url,
                timeout,
                reply,
            } => {
                let res = self
                    .handle_health_check_proxy_provider(&name, &url, timeout)
                    .await;
                send_reply("health_check_proxy_provider", reply, res);
            }
        }
    }
    pub(super) async fn refresh_proxies_internal(&mut self) -> Result<ProxyTopology, CoreError> {
        let mut topology = self.kernel.fetch_proxies().await?;
        let delay_cache = self.state_store.get_delay_cache()?;
        overlay_cached_delays(&mut topology, &delay_cache);
        let providers = self.kernel.fetch_proxy_providers().await.ok();

        self.snapshots.publish_proxies(|proxies| {
            proxies.groups = topology.groups.clone();
            proxies.nodes = topology.nodes.clone();
            if let Some(providers) = providers {
                proxies.providers = providers;
            }
        });

        Ok(topology)
    }

    /// Clears all proxy groups, nodes, and providers from `ProxiesSlice` (used on kernel stop,
    /// unexpected crash, shutdown, and active profile deletion).
    pub(super) fn clear_proxies_slice(&self) {
        let current = self.snapshots.snapshot();
        if current.proxies.groups.is_empty()
            && current.proxies.nodes.is_empty()
            && current.proxies.providers.is_empty()
        {
            return;
        }
        self.snapshots.publish_proxies(|proxies| {
            proxies.groups.clear();
            proxies.nodes.clear();
            proxies.providers.clear();
        });
    }

    pub(super) async fn apply_saved_selections(&mut self, profile_id: &str) {
        let selections = match self.state_store.get_proxy_selections(profile_id) {
            Ok(selections) => selections,
            Err(err) => {
                tracing::warn!(profile_id, error = %err, "failed to load saved proxy selections");
                return;
            }
        };
        if selections.is_empty() {
            return;
        }

        // Fetch live topology first so we gracefully skip missing groups and tolerate temporarily
        // empty provider-backed groups without failing reload or corrupting saved state.
        let topology = match self.kernel.fetch_proxies().await {
            Ok(topo) => topo,
            Err(err) => {
                tracing::warn!(
                    profile_id,
                    error = %err,
                    "skipping saved proxy selection replay because topology fetch failed"
                );
                return;
            }
        };

        for (group, node) in selections {
            let Some(live_group) = topology.groups.iter().find(|g| g.name == group) else {
                tracing::debug!(
                    profile_id,
                    group = %group,
                    "skipping saved selection for group not present in current topology"
                );
                continue;
            };
            if live_group.all.is_empty() {
                tracing::debug!(
                    profile_id,
                    group = %group,
                    "tolerating empty provider/dynamic group during saved selection replay"
                );
                continue;
            }
            if !live_group.all.iter().any(|member| member == &node) {
                tracing::debug!(
                    profile_id,
                    group = %group,
                    node = %node,
                    "skipping saved selection whose node is absent from current group members"
                );
                continue;
            }
            if live_group.now.as_deref() == Some(node.as_str()) {
                continue;
            }
            if let Err(err) = self.kernel.select_proxy(&group, &node).await {
                tracing::warn!(
                    profile_id,
                    group = %group,
                    node = %node,
                    error = %err,
                    "failed to restore saved proxy selection"
                );
            }
        }
    }

    pub(super) async fn handle_select_proxy(
        &mut self,
        group: &str,
        node: &str,
    ) -> Result<(), CoreError> {
        self.kernel.select_proxy(group, node).await?;
        if self.syncable.auto_close_connections {
            if let Err(err) = self.kernel.close_connection(None).await {
                tracing::warn!(
                    group = %group,
                    node = %node,
                    error = %err,
                    "auto-close connections after proxy switch failed"
                );
            } else {
                self.snapshots.publish_activity(|activity| {
                    activity.connections = Arc::new(Vec::new());
                });
            }
        }
        if let Some(active_id) = self.syncable.active_profile_id.as_deref() {
            self.state_store
                .set_proxy_selection(active_id, group, node)?;
        }
        // The kernel already switched; a failed topology refresh must not report the switch as
        // failed. Patch the slice locally so the UI still reflects the new selection.
        if let Err(err) = self.refresh_proxies_internal().await {
            tracing::warn!(
                group = %group,
                node = %node,
                error = %err,
                "proxy topology refresh after selection failed; patching slice locally"
            );
            self.snapshots.publish_proxies(|proxies| {
                if let Some(entry) = proxies.groups.iter_mut().find(|g| g.name == group) {
                    entry.now = Some(node.to_owned());
                }
            });
        }
        Ok(())
    }

    pub(super) async fn handle_unfix_proxy(&mut self, group: &str) -> Result<(), CoreError> {
        self.kernel.unfix_proxy(group).await?;
        if let Some(active_id) = self.syncable.active_profile_id.as_deref() {
            self.state_store.remove_proxy_selection(active_id, group)?;
        }
        // The kernel already cleared the pin; a failed topology refresh is only a warning.
        if let Err(err) = self.refresh_proxies_internal().await {
            tracing::warn!(
                group = %group,
                error = %err,
                "proxy topology refresh after unfix failed; patching slice locally"
            );
            self.snapshots.publish_proxies(|proxies| {
                if let Some(entry) = proxies.groups.iter_mut().find(|g| g.name == group) {
                    entry.fixed = None;
                }
            });
        }
        Ok(())
    }

    pub(super) async fn handle_test_delay(
        &mut self,
        node: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<u16, CoreError> {
        let now = now_unix_secs();
        match self.kernel.test_delay(node, url, timeout).await {
            Ok(delay) => {
                self.state_store.set_delay_ms(node, delay, now)?;
                let mut topology = self.kernel.fetch_proxies().await?;
                let delay_cache = self.state_store.get_delay_cache()?;
                overlay_cached_delays(&mut topology, &delay_cache);
                if let Some(entry) = topology.nodes.get_mut(node) {
                    entry.latest_delay_ms = Some(delay);
                }

                self.snapshots.publish_proxies(|proxies| {
                    proxies.groups = topology.groups;
                    proxies.nodes = topology.nodes;
                });

                Ok(delay)
            }
            Err(err) => {
                // Clear stale cached latency in SQLite & snapshot so timed-out nodes never
                // keep displaying old green latencies.
                let _ = self
                    .state_store
                    .set_delay_ms(node, CLEARED_DELAY_SENTINEL, now);
                self.snapshots.publish_proxies(|proxies| {
                    if let Some(entry) = proxies.nodes.get_mut(node) {
                        entry.latest_delay_ms = None;
                    }
                });
                Err(CoreError::Kernel(err))
            }
        }
    }

    /// Offloads group batch latency probing to a spawned Tokio task so `run_loop` stays responsive.
    pub(super) fn spawn_test_group_delay(
        &self,
        group: String,
        url: String,
        timeout: Duration,
        reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();

        tokio::spawn(async move {
            let topology = match tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    send_reply("test_group_delay", reply, Err(CoreError::ChannelClosed));
                    return;
                }
                res = kernel.fetch_proxies() => res,
            } {
                Ok(topology) => topology,
                Err(err) => {
                    send_reply("test_group_delay", reply, Err(CoreError::Kernel(err)));
                    return;
                }
            };

            let Some(target_group) = topology.groups.iter().find(|g| g.name == group) else {
                send_reply(
                    "test_group_delay",
                    reply,
                    Err(CoreError::InvalidInput(format!(
                        "proxy group `{group}` not found"
                    ))),
                );
                return;
            };

            let group_names: HashSet<&str> =
                topology.groups.iter().map(|g| g.name.as_str()).collect();
            let mut seen = HashSet::new();
            let mut targets = Vec::new();
            for member in &target_group.all {
                if is_builtin_proxy_name(member) || group_names.contains(member.as_str()) {
                    continue;
                }
                if seen.insert(member.as_str()) {
                    targets.push(member.clone());
                }
            }

            run_spawned_delay_probes(kernel, tx, cancel, topology, targets, url, timeout, reply)
                .await;
        });
    }

    /// Offloads all-groups batch latency probing to a spawned Tokio task so `run_loop` stays responsive.
    pub(super) fn spawn_test_all_groups_delay(
        &self,
        url: String,
        timeout: Duration,
        reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();

        tokio::spawn(async move {
            let topology = match tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    send_reply("test_all_groups_delay", reply, Err(CoreError::ChannelClosed));
                    return;
                }
                res = kernel.fetch_proxies() => res,
            } {
                Ok(topology) => topology,
                Err(err) => {
                    send_reply("test_all_groups_delay", reply, Err(CoreError::Kernel(err)));
                    return;
                }
            };

            let group_names: HashSet<&str> =
                topology.groups.iter().map(|g| g.name.as_str()).collect();
            let mut seen = HashSet::new();
            let mut targets = Vec::new();

            for group in topology.groups.iter().filter(|g| !g.hidden) {
                for member in &group.all {
                    if is_builtin_proxy_name(member) || group_names.contains(member.as_str()) {
                        continue;
                    }
                    if seen.insert(member.as_str()) {
                        targets.push(member.clone());
                    }
                }
            }

            run_spawned_delay_probes(kernel, tx, cancel, topology, targets, url, timeout, reply)
                .await;
        });
    }

    pub(super) fn commit_delay_batch_results(
        &mut self,
        mut topology: ProxyTopology,
        measured: Vec<(String, Option<u16>)>,
    ) -> Result<BatchDelayResults, CoreError> {
        let now = now_unix_secs();
        let mut results = BTreeMap::new();
        for (node, delay) in measured {
            match delay {
                Some(ms) if ms > 0 => {
                    self.state_store.set_delay_ms(&node, ms, now)?;
                    results.insert(node, Some(ms));
                }
                _ => {
                    // Clear stale latency in SQLite when a node times out / returns 0.
                    self.state_store
                        .set_delay_ms(&node, CLEARED_DELAY_SENTINEL, now)?;
                    results.insert(node, None);
                }
            }
        }

        let delay_cache = self.state_store.get_delay_cache()?;
        overlay_cached_delays(&mut topology, &delay_cache);
        for (node, delay) in &results {
            if let Some(entry) = topology.nodes.get_mut(node) {
                entry.latest_delay_ms = *delay;
            }
        }

        self.snapshots.publish_proxies(|proxies| {
            proxies.groups = topology.groups;
            proxies.nodes = topology.nodes;
        });

        Ok(results)
    }

    pub(super) async fn handle_refresh_proxy_providers(
        &mut self,
    ) -> Result<Vec<ProxyProviderInfo>, CoreError> {
        let providers = self.kernel.fetch_proxy_providers().await?;
        self.snapshots.publish_proxies(|proxies| {
            proxies.providers = providers.clone();
        });
        Ok(providers)
    }

    pub(super) async fn handle_update_provider(
        &mut self,
        kind: ProviderKind,
        name: &str,
    ) -> Result<(), CoreError> {
        self.kernel.update_provider(kind, name).await?;
        match kind {
            ProviderKind::Rule => {
                let _ = self.handle_refresh_rules().await?;
            }
            ProviderKind::Proxy => self.refresh_proxies_after_mutation("update_provider").await,
        }
        Ok(())
    }

    pub(super) async fn handle_update_all_providers(
        &mut self,
        kind: ProviderKind,
    ) -> Result<(), CoreError> {
        let mut first_error: Option<CoreError> = None;
        match kind {
            ProviderKind::Rule => {
                let snapshot = self.kernel.fetch_rules().await?;
                for provider in &snapshot.providers {
                    if let Err(err) = self
                        .kernel
                        .update_provider(ProviderKind::Rule, &provider.name)
                        .await
                        && first_error.is_none()
                    {
                        first_error = Some(CoreError::Kernel(err));
                    }
                }
                let _ = self.handle_refresh_rules().await?;
            }
            ProviderKind::Proxy => {
                let providers = self.kernel.fetch_proxy_providers().await?;
                for provider in &providers {
                    if let Err(err) = self
                        .kernel
                        .update_provider(ProviderKind::Proxy, &provider.name)
                        .await
                        && first_error.is_none()
                    {
                        first_error = Some(CoreError::Kernel(err));
                    }
                }
                self.refresh_proxies_after_mutation("update_all_providers")
                    .await;
            }
        }
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    pub(super) async fn handle_health_check_proxy_provider(
        &mut self,
        name: &str,
        url: &str,
        timeout: Duration,
    ) -> Result<(), CoreError> {
        self.kernel
            .health_check_proxy_provider(name, url, timeout)
            .await?;
        self.refresh_proxies_after_mutation("health_check_proxy_provider")
            .await;
        Ok(())
    }

    /// Refreshes the proxy topology after a kernel mutation that already succeeded; a refresh
    /// failure is logged instead of turning the successful mutation into an error.
    async fn refresh_proxies_after_mutation(&mut self, action: &'static str) {
        if let Err(err) = self.refresh_proxies_internal().await {
            tracing::warn!(
                action,
                error = %err,
                "proxy topology refresh after a successful kernel mutation failed"
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_spawned_delay_probes<K: ProxyKernel>(
    kernel: Arc<K>,
    tx: tokio::sync::mpsc::UnboundedSender<InternalEvent>,
    cancel: tokio_util::sync::CancellationToken,
    topology: ProxyTopology,
    targets: Vec<String>,
    url: String,
    timeout: Duration,
    reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
) {
    let probe_fut = stream::iter(targets)
        .map(|node| {
            let kernel = Arc::clone(&kernel);
            let probe_url = url.clone();
            async move {
                let delay = kernel.test_delay(&node, &probe_url, timeout).await.ok();
                (node, delay)
            }
        })
        .buffer_unordered(MAX_CONCURRENT_DELAY_TESTS)
        .collect::<Vec<_>>();

    let measured = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            send_reply("test_group_delay", reply, Err(CoreError::ChannelClosed));
            return;
        }
        res = probe_fut => res,
    };

    let _ = tx.send(InternalEvent::DelayBatch {
        topology,
        measured,
        reply,
    });
}

pub(super) fn overlay_cached_delays(
    topology: &mut ProxyTopology,
    delay_cache: &BTreeMap<String, u16>,
) {
    for (name, node) in &mut topology.nodes {
        if node.latest_delay_ms.is_none()
            && let Some(&cached) = delay_cache.get(name)
            && cached > CLEARED_DELAY_SENTINEL
        {
            node.latest_delay_ms = Some(cached);
        }
    }
}

fn is_builtin_proxy_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_uppercase().as_str(),
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE"
    )
}
