//! Proxy topology, selection persistence, non-blocking delay testing, and external providers.

mod target;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use tokio::sync::{Semaphore, oneshot};
use tokio_util::sync::CancellationToken;
use verve_kernel::{
    ConnectionInfo, KernelError, ProviderKind, ProxyDelayState, ProxyGroup, ProxyGroupKind,
    ProxyKernel, ProxyProviderInfo, ProxyTopology, TelemetryEvent, TelemetryKind,
};

use crate::commands::{BatchDelayResults, ProviderBatchUpdateReport, ProxyCommand};
use crate::coordinator::{AppCoordinator, InternalEvent, now_unix_secs, send_reply};
use crate::error::CoreError;
use crate::snapshot::{RuleProviderBatchProgress, RuleProviderUpdateState, is_builtin_proxy_name};

/// Maximum number of concurrent `update_provider` calls during `UpdateAllProviders`.
pub(crate) const MAX_PROVIDER_UPDATE_CONCURRENCY: usize = 4;

/// Latency probes in flight per test batch.
///
/// Kept moderate (12 instead of 32) to prevent burst congestion on weak links,
/// NAT tables, and local IPC pipes while keeping large-group tests snappy.
const MAX_CONCURRENT_DELAY_TESTS: usize = 12;

/// Per-slot launch stagger applied across the opening wave of a multi-node batch
/// (`idx * 25 ms` for the first `MAX_CONCURRENT_DELAY_TESTS` targets) so probes do
/// not hit the kernel and uplink in a single millisecond burst.
const BATCH_PROBE_STAGGER_STEP: Duration = Duration::from_millis(25);

/// Maximum retries for a single probe when it fails with a timeout error.
const MAX_DELAY_TIMEOUT_RETRIES: usize = 1;

/// Short pause before retrying a timed-out probe.
const DELAY_RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// How often a running latency test publishes the results that arrived since the last update.
const DELAY_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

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
            ProxyCommand::ProbeService {
                service,
                node,
                timeout,
                reply,
            } => {
                self.spawn_endpoint_batch(service, node, timeout, reply);
            }
            ProxyCommand::DiagnoseTarget {
                target,
                timeout,
                reply,
            } => {
                self.spawn_system_probe(target, timeout, reply);
            }
            ProxyCommand::ProbeTarget {
                node,
                target,
                timeout,
                reply,
            } => {
                self.spawn_target_probe(node, target, timeout, reply);
            }
            ProxyCommand::TestDelay {
                node,
                url,
                timeout,
                reply,
            } => {
                self.spawn_delay_test(
                    DelayScope::Node { node, url },
                    timeout,
                    DelayReply::Single(reply),
                );
            }
            ProxyCommand::TestGroupDelay {
                group,
                url,
                timeout,
                reply,
            } => {
                self.spawn_delay_test(
                    DelayScope::Group { group, url },
                    timeout,
                    DelayReply::Batch {
                        action: "test_group_delay",
                        reply,
                    },
                );
            }
            ProxyCommand::TestAllGroupsDelay {
                url,
                timeout,
                reply,
            } => {
                self.spawn_delay_test(
                    DelayScope::AllGroups { url },
                    timeout,
                    DelayReply::Batch {
                        action: "test_all_groups_delay",
                        reply,
                    },
                );
            }
            ProxyCommand::UpdateProvider { kind, name, reply } => {
                self.spawn_update_provider(kind, name, reply);
            }
            ProxyCommand::UpdateAllProviders { kind, reply } => {
                self.spawn_update_all_providers(kind, reply);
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
                self.spawn_health_check_proxy_provider(name, url, timeout, reply);
            }
        }
    }
    pub(super) async fn refresh_proxies_internal(&mut self) -> Result<ProxyTopology, CoreError> {
        let mut topology = self.kernel.fetch_proxies().await?;
        let delay_cache = self.state_store.get_delay_cache_entries()?;
        overlay_cached_delays(&mut topology, &delay_cache, &self.session_delay_states);
        let providers = self.kernel.fetch_proxy_providers().await.ok();
        let existing_providers = self.snapshots.snapshot().proxies.providers.clone();
        let provider_slice = providers
            .as_deref()
            .unwrap_or(existing_providers.as_slice());
        backfill_dialer_proxies(
            &mut topology,
            Some(provider_slice),
            &self.compiled_dialer_proxies,
        );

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
    ///
    /// Latency test batches still in flight are discarded, so their failed probes against the
    /// stopped kernel never overwrite cached latencies.
    pub(super) fn clear_proxies_slice(&mut self) {
        self.delay_tests.discard_all();
        self.session_delay_states.clear();
        let current = self.snapshots.snapshot();
        if !(current.proxies.groups.is_empty()
            && current.proxies.nodes.is_empty()
            && current.proxies.providers.is_empty()
            && current.proxies.delay_testing.is_empty())
        {
            self.snapshots.publish_proxies(|proxies| {
                proxies.groups.clear();
                proxies.nodes.clear();
                proxies.providers.clear();
                proxies.delay_testing.clear();
            });
        }
        if !current.activity.rule_provider_updates.is_empty()
            || current.activity.rule_provider_batch.is_some()
        {
            self.snapshots.publish_activity(|activity| {
                activity.rule_provider_updates.clear();
                activity.rule_provider_batch = None;
            });
        }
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
                if !topology.groups.is_empty() {
                    tracing::debug!(
                        profile_id,
                        group = %group,
                        "pruning stale saved selection for group absent from current topology"
                    );
                    let _ = self.state_store.remove_proxy_selection(profile_id, &group);
                }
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
                    "pruning stale saved selection whose node is absent from current group members"
                );
                let _ = self.state_store.remove_proxy_selection(profile_id, &group);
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

    /// Closes active connections whose routing `chains` include `group` (leaving `DIRECT`, SSH,
    /// and unrelated proxy groups untouched). Falls back to closing all connections only when
    /// fetching the live connections snapshot is unsupported by the kernel backend.
    async fn close_connections_for_group(&mut self, group: &str) {
        let connections = self.fetch_active_connections_for_close().await;
        match connections {
            Some(conns) => {
                let matching_ids: Vec<String> = conns
                    .into_iter()
                    .filter(|conn| conn.chains.iter().any(|c| c == group))
                    .map(|conn| conn.id)
                    .collect();
                if matching_ids.is_empty() {
                    return;
                }
                let mut closed = HashSet::with_capacity(matching_ids.len());
                for id in &matching_ids {
                    match self.kernel.close_connection(Some(id)).await {
                        Ok(()) => {
                            closed.insert(id.clone());
                        }
                        Err(err) => {
                            tracing::debug!(
                                group = %group,
                                connection_id = %id,
                                error = %err,
                                "failed to close group-scoped connection"
                            );
                        }
                    }
                }
                if !closed.is_empty() {
                    self.snapshots.publish_activity(|activity| {
                        let remaining: Vec<_> = activity
                            .connections
                            .iter()
                            .filter(|conn| !closed.contains(&conn.id))
                            .cloned()
                            .collect();
                        activity.connections = Arc::new(remaining);
                    });
                }
            }
            None => {
                if let Err(err) = self.kernel.close_connection(None).await {
                    tracing::warn!(
                        group = %group,
                        error = %err,
                        "auto-close connections fallback failed"
                    );
                } else {
                    self.snapshots.publish_activity(|activity| {
                        activity.connections = Arc::new(Vec::new());
                    });
                }
            }
        }
    }

    async fn fetch_active_connections_for_close(&mut self) -> Option<Vec<ConnectionInfo>> {
        if self.telemetry.ref_count(TelemetryKind::Connections) > 0 {
            return Some((*self.snapshots.snapshot().activity.connections).clone());
        }
        let open_res = tokio::time::timeout(
            Duration::from_secs(1),
            self.kernel.open_telemetry(TelemetryKind::Connections),
        )
        .await;
        let Ok(Ok(mut stream)) = open_res else {
            return None;
        };
        let frame = tokio::time::timeout(Duration::from_secs(1), stream.next()).await;
        match frame {
            Ok(Some(Ok(TelemetryEvent::Connections { connections, .. }))) => Some(connections),
            _ => None,
        }
    }

    pub(super) async fn handle_select_proxy(
        &mut self,
        group: &str,
        node: &str,
    ) -> Result<(), CoreError> {
        self.kernel.select_proxy(group, node).await?;
        if self.syncable.auto_close_connections {
            self.close_connections_for_group(group).await;
        }
        if let Some(active_id) = self.syncable.active_profile_id.as_deref() {
            self.state_store
                .set_proxy_selection(active_id, group, node)?;
        }
        // The kernel already switched; a failed topology refresh must not report the switch as
        // failed. Patch the slice locally so the UI still reflects the new selection (and `fixed`
        // pin for URLTest / Fallback / Smart groups).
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
                    if matches!(
                        entry.kind,
                        ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::Smart
                    ) {
                        entry.fixed = Some(node.to_owned());
                    }
                }
            });
        }
        self.mark_exit_ip_stale();
        Ok(())
    }

    pub(super) async fn handle_unfix_proxy(&mut self, group: &str) -> Result<(), CoreError> {
        self.kernel.unfix_proxy(group).await?;
        if self.syncable.auto_close_connections {
            self.close_connections_for_group(group).await;
        }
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
        self.mark_exit_ip_stale();
        Ok(())
    }

    /// Runs a latency test on a spawned task so `run_loop` stays responsive; results stream
    /// back through [`InternalEvent::DelayProgress`] and the reply follows
    /// [`InternalEvent::DelayFinished`].
    pub(super) fn spawn_delay_test(
        &mut self,
        scope: DelayScope,
        timeout: Duration,
        reply: DelayReply,
    ) {
        let batch = self.delay_tests.next_batch();
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.delay_tests.child_token();
        let semaphore = self.delay_tests.semaphore();
        tokio::spawn(run_delay_test(
            kernel, tx, cancel, semaphore, batch, scope, timeout, reply,
        ));
    }

    /// Marks the resolved targets of `batch` as in flight.
    pub(super) fn start_delay_batch(&mut self, batch: DelayBatchId, nodes: Vec<String>) {
        if !self.delay_tests.start(batch, nodes) {
            return;
        }
        let testing = self.delay_tests.in_flight();
        self.snapshots.publish_proxies(|proxies| {
            proxies.delay_testing = testing;
        });
    }

    /// Caches and publishes latency results of a live batch; results of a discarded batch or
    /// older overlapping batch for a node are dropped.
    pub(super) fn apply_delay_results(
        &mut self,
        batch: DelayBatchId,
        measured: Vec<(String, ProxyDelayState)>,
    ) {
        if measured.is_empty() || !self.delay_tests.complete(batch, &measured) {
            return;
        }
        let accepted: Vec<(String, ProxyDelayState)> = measured
            .into_iter()
            .filter(|(node, _)| self.delay_tests.accepts_result(batch, node))
            .collect();
        let now = now_unix_secs();
        for (node, state) in &accepted {
            // Persist only valid `Measured` delays (`>= 1`); failed/timed-out probes write the
            // `0` cleared sentinel so a stale latency is never resurrected across refreshes or
            // restarts, while `Timeout` / `Error` remain strictly in memory.
            let normalized = match *state {
                ProxyDelayState::Measured { delay_ms } => ProxyDelayState::Measured {
                    delay_ms: delay_ms.max(1),
                },
                other => other,
            };
            let stored = normalized.measured_ms().unwrap_or(CLEARED_DELAY_SENTINEL);
            if let Err(err) = self.state_store.set_delay_ms(node, stored, now) {
                tracing::warn!(node = %node, error = %err, "failed to cache latency result");
            }
            match normalized {
                ProxyDelayState::Timeout | ProxyDelayState::Error => {
                    self.session_delay_states
                        .insert(node.clone(), (normalized, now));
                }
                ProxyDelayState::Measured { .. } | ProxyDelayState::Untested => {
                    self.session_delay_states.remove(node);
                }
            }
        }
        let testing = self.delay_tests.in_flight();
        self.snapshots.publish_proxies(|proxies| {
            for (node, state) in &accepted {
                if let Some(entry) = proxies.nodes.get_mut(node) {
                    let normalized = match *state {
                        ProxyDelayState::Measured { delay_ms } => ProxyDelayState::Measured {
                            delay_ms: delay_ms.max(1),
                        },
                        other => other,
                    };
                    entry.set_delay_state(normalized, Some(now));
                }
            }
            proxies.delay_testing = testing;
        });
    }

    /// Applies the last results of a batch, publishes the topology fetched after its probes,
    /// and answers the caller.
    pub(super) fn finish_delay_batch(&mut self, finished: DelayFinished) {
        let DelayFinished {
            batch,
            topology,
            unsent,
            outcomes,
            reply,
        } = finished;
        if self.delay_tests.is_live(batch) {
            self.apply_delay_results(batch, unsent);
            let now = now_unix_secs();
            let accepted_outcomes: Vec<(String, ProxyDelayState)> = outcomes
                .iter()
                .filter(|(node, _)| self.delay_tests.accepts_result(batch, node))
                .map(|(node, outcome)| (node.clone(), probe_delay_state(outcome)))
                .collect();
            self.delay_tests.finish(batch);
            let testing = self.delay_tests.in_flight();
            match topology {
                Some(mut topology) => {
                    match self.state_store.get_delay_cache_entries() {
                        Ok(cache) => {
                            overlay_cached_delays(
                                &mut topology,
                                &cache,
                                &self.session_delay_states,
                            );
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to read cached latencies");
                        }
                    }
                    let providers = self.snapshots.snapshot().proxies.providers.clone();
                    backfill_dialer_proxies(
                        &mut topology,
                        Some(&providers),
                        &self.compiled_dialer_proxies,
                    );
                    for (node, state) in &accepted_outcomes {
                        if let Some(entry) = topology.nodes.get_mut(node) {
                            entry.set_delay_state(*state, Some(now));
                        }
                    }
                    self.snapshots.publish_proxies(|proxies| {
                        proxies.groups = topology.groups;
                        proxies.nodes = topology.nodes;
                        proxies.delay_testing = testing;
                    });
                }
                None => {
                    if self.snapshots.snapshot().proxies.delay_testing != testing {
                        self.snapshots.publish_proxies(|proxies| {
                            proxies.delay_testing = testing;
                        });
                    }
                }
            }
        }
        reply.complete(outcomes);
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

    fn spawn_update_provider(
        &self,
        kind: ProviderKind,
        name: String,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        if kind == ProviderKind::Rule {
            let provider_name = name.clone();
            self.snapshots.publish_activity(|activity| {
                activity
                    .rule_provider_updates
                    .insert(provider_name, RuleProviderUpdateState::Updating);
            });
        }
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = kernel.update_provider(kind, &name) => res.map_err(CoreError::from),
            };
            let _ = tx.send(InternalEvent::ProviderOperationCompleted {
                kind,
                action: "update_provider",
                provider_name: Some(name),
                result,
                reply,
            });
        });
    }

    fn spawn_update_all_providers(
        &self,
        kind: ProviderKind,
        reply: Option<oneshot::Sender<Result<ProviderBatchUpdateReport, CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let progress_tx = tx.clone();
            let work = async move {
                let names: Vec<String> = match kind {
                    ProviderKind::Rule => kernel
                        .fetch_rules()
                        .await?
                        .providers
                        .into_iter()
                        .map(|p| p.name)
                        .collect(),
                    ProviderKind::Proxy => kernel
                        .fetch_proxy_providers()
                        .await?
                        .into_iter()
                        .map(|p| p.name)
                        .collect(),
                };
                let total = names.len();
                if kind == ProviderKind::Rule && total > 0 {
                    let _ = progress_tx.send(InternalEvent::RuleProviderBatchStarted {
                        names: names.clone(),
                    });
                }

                let mut updated = 0usize;
                let mut failed: Vec<(String, String)> = Vec::new();
                let mut completed = 0usize;

                let mut tasks = stream::iter(names.into_iter().map(|name| {
                    let kernel = Arc::clone(&kernel);
                    async move {
                        let res = kernel.update_provider(kind, &name).await;
                        (name, res)
                    }
                }))
                .buffer_unordered(MAX_PROVIDER_UPDATE_CONCURRENCY);

                while let Some((name, res)) = tasks.next().await {
                    completed += 1;
                    let error = match res {
                        Ok(()) => {
                            updated += 1;
                            None
                        }
                        Err(err) => {
                            let message = err.to_string();
                            failed.push((name.clone(), message.clone()));
                            Some(message)
                        }
                    };
                    if kind == ProviderKind::Rule {
                        let _ = progress_tx.send(InternalEvent::RuleProviderBatchProgress {
                            name,
                            error,
                            completed,
                            total,
                        });
                    }
                }

                failed.sort_by(|(a, _), (b, _)| a.cmp(b));
                Ok::<ProviderBatchUpdateReport, CoreError>(ProviderBatchUpdateReport {
                    updated,
                    failed,
                })
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = work => res,
            };
            let _ = tx.send(InternalEvent::ProviderBatchOperationCompleted {
                kind,
                result,
                reply,
            });
        });
    }

    fn spawn_health_check_proxy_provider(
        &self,
        name: String,
        url: String,
        timeout: Duration,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        let kernel = Arc::clone(&self.kernel);
        let tx = self.internal_tx.clone();
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                res = kernel.health_check_proxy_provider(&name, &url, timeout) => {
                    res.map_err(CoreError::from)
                }
            };
            let _ = tx.send(InternalEvent::ProviderOperationCompleted {
                kind: ProviderKind::Proxy,
                action: "health_check_proxy_provider",
                provider_name: None,
                result,
                reply,
            });
        });
    }

    pub(super) fn apply_rule_provider_batch_started(&self, names: Vec<String>) {
        let total = names.len();
        self.snapshots.publish_activity(|activity| {
            for name in names {
                activity
                    .rule_provider_updates
                    .insert(name, RuleProviderUpdateState::Updating);
            }
            activity.rule_provider_batch = Some(RuleProviderBatchProgress {
                completed: 0,
                total,
            });
        });
    }

    pub(super) fn apply_rule_provider_batch_progress(
        &self,
        name: String,
        error: Option<String>,
        completed: usize,
        total: usize,
    ) {
        self.snapshots.publish_activity(|activity| {
            match error {
                Some(message) => {
                    activity
                        .rule_provider_updates
                        .insert(name, RuleProviderUpdateState::Failed { message });
                }
                None => {
                    activity.rule_provider_updates.remove(&name);
                }
            }
            if activity.rule_provider_batch.is_some() {
                activity.rule_provider_batch = Some(RuleProviderBatchProgress { completed, total });
            }
        });
    }

    pub(super) async fn finish_provider_operation(
        &mut self,
        kind: ProviderKind,
        action: &'static str,
        provider_name: Option<String>,
        result: Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if kind == ProviderKind::Rule
            && let Some(name) = provider_name
        {
            self.snapshots.publish_activity(|activity| match &result {
                Ok(()) => {
                    activity.rule_provider_updates.remove(&name);
                }
                Err(err) => {
                    activity.rule_provider_updates.insert(
                        name,
                        RuleProviderUpdateState::Failed {
                            message: err.to_string(),
                        },
                    );
                }
            });
        }
        if result.is_ok() {
            match kind {
                ProviderKind::Rule => {
                    if let Err(err) = self.handle_refresh_rules().await {
                        tracing::warn!(action, error = %err, "rule snapshot refresh after provider update failed");
                        return Err(err);
                    }
                }
                ProviderKind::Proxy => {
                    if action == "update_provider"
                        && let Some(active_id) = self.syncable.active_profile_id.clone()
                    {
                        self.apply_saved_selections(&active_id).await;
                    }
                    self.refresh_proxies_after_mutation(action).await;
                }
            }
        }
        result
    }

    pub(super) async fn finish_provider_batch_operation(
        &mut self,
        kind: ProviderKind,
        result: Result<ProviderBatchUpdateReport, CoreError>,
    ) -> Result<ProviderBatchUpdateReport, CoreError> {
        if kind == ProviderKind::Rule {
            self.snapshots.publish_activity(|activity| {
                activity.rule_provider_batch = None;
                activity
                    .rule_provider_updates
                    .retain(|_, state| !matches!(state, RuleProviderUpdateState::Updating));
            });
        }
        if result.is_ok() {
            match kind {
                ProviderKind::Rule => {
                    if let Err(err) = self.handle_refresh_rules().await {
                        tracing::warn!(
                            action = "update_all_providers",
                            error = %err,
                            "rule snapshot refresh after batch provider update failed"
                        );
                    }
                }
                ProviderKind::Proxy => {
                    if let Some(active_id) = self.syncable.active_profile_id.clone() {
                        self.apply_saved_selections(&active_id).await;
                    }
                    self.refresh_proxies_after_mutation("update_all_providers")
                        .await;
                }
            }
        }
        result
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

/// Identifies a latency test batch; batches started before the last
/// [`DelayTests::discard_all`] are stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DelayBatchId {
    generation: u64,
    id: u64,
}

/// Latency test batches in flight.
#[derive(Debug)]
pub(crate) struct DelayTests {
    generation: u64,
    next_id: u64,
    /// Root shutdown token used to derive per-generation cancellation tokens.
    shutdown_token: CancellationToken,
    /// Per-generation token cancelled immediately whenever [`Self::discard_all`] is called so
    /// obsolete latency probes stop burning sockets right away.
    generation_token: CancellationToken,
    /// Global concurrency cap shared across overlapping delay batches.
    semaphore: Arc<Semaphore>,
    /// Allow at most one explicit target probe, also subject to the shared budget.
    target_slot: Arc<Semaphore>,
    /// Nodes of each live batch whose results have not arrived yet.
    pending: BTreeMap<u64, BTreeSet<String>>,
    /// Highest batch sequence id started for each node in the current generation, ensuring older
    /// slower batches never overwrite newer latency measurements.
    latest_node_batch: HashMap<String, u64>,
}

impl DelayTests {
    pub(super) fn new(shutdown_token: CancellationToken) -> Self {
        let generation_token = shutdown_token.child_token();
        Self {
            generation: 0,
            next_id: 0,
            shutdown_token,
            generation_token,
            target_slot: Arc::new(Semaphore::new(1)),
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_DELAY_TESTS)),
            pending: BTreeMap::new(),
            latest_node_batch: HashMap::new(),
        }
    }

    fn child_token(&self) -> CancellationToken {
        self.generation_token.child_token()
    }

    fn try_acquire_probe(&self, count: u32) -> Option<[tokio::sync::OwnedSemaphorePermit; 2]> {
        Some([
            Arc::clone(&self.target_slot).try_acquire_owned().ok()?,
            self.semaphore().try_acquire_many_owned(count).ok()?,
        ])
    }

    fn semaphore(&self) -> Arc<Semaphore> {
        Arc::clone(&self.semaphore)
    }

    fn next_batch(&mut self) -> DelayBatchId {
        self.next_id += 1;
        DelayBatchId {
            generation: self.generation,
            id: self.next_id,
        }
    }

    /// Cancels every in-flight batch immediately and rotates the generation token so later events
    /// from obsolete probes are ignored.
    fn discard_all(&mut self) {
        self.generation += 1;
        self.generation_token.cancel();
        self.generation_token = self.shutdown_token.child_token();
        self.pending.clear();
        self.latest_node_batch.clear();
    }

    fn is_live(&self, batch: DelayBatchId) -> bool {
        batch.generation == self.generation
    }

    fn accepts_result(&self, batch: DelayBatchId, node: &str) -> bool {
        self.is_live(batch) && self.latest_node_batch.get(node).copied().unwrap_or(0) <= batch.id
    }

    /// Registers the targets of `batch`; returns `false` for a stale batch.
    fn start(&mut self, batch: DelayBatchId, nodes: Vec<String>) -> bool {
        if !self.is_live(batch) {
            return false;
        }
        for node in &nodes {
            self.latest_node_batch
                .entry(node.clone())
                .and_modify(|latest| *latest = (*latest).max(batch.id))
                .or_insert(batch.id);
        }
        self.pending.insert(batch.id, nodes.into_iter().collect());
        true
    }

    /// Removes measured nodes from the batch's pending set; returns `false` for a stale batch.
    fn complete(&mut self, batch: DelayBatchId, measured: &[(String, ProxyDelayState)]) -> bool {
        if !self.is_live(batch) {
            return false;
        }
        if let Some(pending) = self.pending.get_mut(&batch.id) {
            for (node, _) in measured {
                pending.remove(node);
            }
        }
        true
    }

    fn finish(&mut self, batch: DelayBatchId) {
        self.pending.remove(&batch.id);
    }

    /// Nodes with a probe in flight across all live batches.
    fn in_flight(&self) -> BTreeSet<String> {
        self.pending.values().flatten().cloned().collect()
    }
}

/// Which nodes a latency test probes.
#[derive(Debug)]
pub(crate) enum DelayScope {
    /// One node against `url`.
    Node { node: String, url: String },
    /// Leaf members of `group` against the group's test URL, or `url` when it has none.
    Group { group: String, url: String },
    /// Each leaf node of the visible groups once, against the test URL of the first visible
    /// group containing it, or `url` when that group has none.
    AllGroups { url: String },
}

struct GroupDelayTarget {
    group_name: String,
    group_url: String,
    leaf_nodes: Vec<String>,
}

struct ResolvedDelayPlan {
    /// Automatic groups (`URLTest` / `Fallback` / `Smart`) to probe via
    /// `GET /group/{group}/delay` so Mihomo immediately re-evaluates their automatic selection.
    group_delay_targets: Vec<GroupDelayTarget>,
    targets: Vec<(String, String)>,
}

impl DelayScope {
    /// Resolves `(node, url)` probe targets, fetching the topology when needed.
    async fn resolve<K: ProxyKernel>(self, kernel: &K) -> Result<ResolvedDelayPlan, CoreError> {
        match self {
            Self::Node { node, url } => {
                if is_builtin_proxy_name(&node) {
                    return Err(CoreError::InvalidInput(format!(
                        "built-in proxy `{node}` cannot be delay-tested"
                    )));
                }
                Ok(ResolvedDelayPlan {
                    group_delay_targets: Vec::new(),
                    targets: vec![(node, url)],
                })
            }
            Self::Group { group, url } => {
                let topology = kernel.fetch_proxies().await?;
                let target = topology
                    .groups
                    .iter()
                    .find(|g| g.name == group)
                    .ok_or_else(|| {
                        CoreError::InvalidInput(format!("proxy group `{group}` not found"))
                    })?;
                let targets = delay_targets(&topology, std::iter::once(target), &url);
                let group_delay_targets = if matches!(
                    target.kind,
                    ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::Smart
                ) {
                    vec![GroupDelayTarget {
                        group_name: target.name.clone(),
                        group_url: target.effective_test_url(&url).to_owned(),
                        leaf_nodes: targets.iter().map(|(node, _)| node.clone()).collect(),
                    }]
                } else {
                    Vec::new()
                };
                Ok(ResolvedDelayPlan {
                    group_delay_targets,
                    targets,
                })
            }
            Self::AllGroups { url } => {
                let topology = kernel.fetch_proxies().await?;
                // Include hidden groups as well so leaf nodes reachable only through hidden
                // groups are still tested.
                let targets = delay_targets(&topology, topology.groups.iter(), &url);
                let mut group_delay_targets = Vec::new();
                for group in &topology.groups {
                    if !matches!(
                        group.kind,
                        ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::Smart
                    ) {
                        continue;
                    }
                    let leaf_nodes: Vec<String> =
                        delay_targets(&topology, std::iter::once(group), &url)
                            .into_iter()
                            .map(|(node, _)| node)
                            .collect();
                    if !leaf_nodes.is_empty() {
                        group_delay_targets.push(GroupDelayTarget {
                            group_name: group.name.clone(),
                            group_url: group.effective_test_url(&url).to_owned(),
                            leaf_nodes,
                        });
                    }
                }
                Ok(ResolvedDelayPlan {
                    group_delay_targets,
                    targets,
                })
            }
        }
    }
}

/// Leaf members of `groups` (recursively expanding nested sub-groups with cycle protection),
/// each listed once with the test URL of the first group naming it.
fn delay_targets<'a>(
    topology: &ProxyTopology,
    groups: impl Iterator<Item = &'a ProxyGroup>,
    default_url: &str,
) -> Vec<(String, String)> {
    let groups_by_name: HashMap<&str, &ProxyGroup> = topology
        .groups
        .iter()
        .map(|g| (g.name.as_str(), g))
        .collect();
    let mut visited_groups = HashSet::new();
    let mut seen_nodes = HashSet::new();
    let mut targets = Vec::new();
    for group in groups {
        collect_group_delay_targets(
            group,
            default_url,
            &groups_by_name,
            &mut visited_groups,
            &mut seen_nodes,
            &mut targets,
        );
    }
    targets
}

fn collect_group_delay_targets<'a>(
    group: &'a ProxyGroup,
    inherited_default_url: &str,
    groups_by_name: &HashMap<&'a str, &'a ProxyGroup>,
    visited_groups: &mut HashSet<&'a str>,
    seen_nodes: &mut HashSet<&'a str>,
    targets: &mut Vec<(String, String)>,
) {
    if !visited_groups.insert(group.name.as_str()) {
        return;
    }
    let url = group.effective_test_url(inherited_default_url);
    for member in &group.all {
        if is_builtin_proxy_name(member) {
            continue;
        }
        if let Some(sub_group) = groups_by_name.get(member.as_str()) {
            collect_group_delay_targets(
                sub_group,
                url,
                groups_by_name,
                visited_groups,
                seen_nodes,
                targets,
            );
        } else if seen_nodes.insert(member.as_str()) {
            targets.push((member.clone(), url.to_owned()));
        }
    }
}

/// Final report of a latency test task.
#[derive(Debug)]
pub(crate) struct DelayFinished {
    batch: DelayBatchId,
    /// Topology fetched after the probes, so automatic groups show the node they picked.
    topology: Option<ProxyTopology>,
    /// Results not yet sent in a progress event.
    unsent: Vec<(String, ProxyDelayState)>,
    /// Every probe outcome of the batch.
    outcomes: Vec<(String, Result<u16, KernelError>)>,
    reply: DelayReply,
}

/// Reply channel of a latency test command.
#[derive(Debug)]
pub(crate) enum DelayReply {
    /// `TestDelay`: the node's delay or the kernel error.
    Single(Option<oneshot::Sender<Result<u16, CoreError>>>),
    /// `TestGroupDelay` / `TestAllGroupsDelay`: per-node delays (`None` for failed probes).
    Batch {
        action: &'static str,
        reply: Option<oneshot::Sender<Result<BatchDelayResults, CoreError>>>,
    },
}

impl DelayReply {
    fn fail(self, err: CoreError) {
        match self {
            Self::Single(reply) => send_reply("test_delay", reply, Err(err)),
            Self::Batch { action, reply } => send_reply(action, reply, Err(err)),
        }
    }

    fn complete(self, outcomes: Vec<(String, Result<u16, KernelError>)>) {
        match self {
            Self::Single(reply) => {
                let res = match outcomes.into_iter().next() {
                    Some((_, Ok(delay))) => Ok(delay),
                    Some((_, Err(err))) => Err(CoreError::Kernel(err)),
                    None => Err(CoreError::ChannelClosed),
                };
                send_reply("test_delay", reply, res);
            }
            Self::Batch { action, reply } => {
                let results = outcomes
                    .iter()
                    .map(|(node, outcome)| (node.clone(), probe_delay(outcome)))
                    .collect();
                send_reply(action, reply, Ok(results));
            }
        }
    }
}

/// Delay of a successful probe (`0ms` alive readings are clamped to `1ms` so they never collide
/// with the `0` timeout sentinel in SQLite); `None` for failures.
fn probe_delay(outcome: &Result<u16, KernelError>) -> Option<u16> {
    match outcome {
        Ok(delay) => Some((*delay).max(1)),
        Err(_) => None,
    }
}

/// Structured four-state latency outcome derived from a kernel probe result.
fn probe_delay_state(outcome: &Result<u16, KernelError>) -> ProxyDelayState {
    match outcome {
        Ok(delay) => ProxyDelayState::Measured {
            delay_ms: (*delay).max(1),
        },
        Err(err) if is_timeout_delay_error(err) => ProxyDelayState::Timeout,
        Err(_) => ProxyDelayState::Error,
    }
}

/// Returns `true` when `err` indicates a probe timeout (either local IPC/request timeout or
/// Mihomo's `504 Gateway Timeout` / timeout message) that warrants a single retry.
fn is_timeout_delay_error(err: &KernelError) -> bool {
    match err {
        KernelError::Timeout => true,
        KernelError::Protocol(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("504") || lower.contains("timeout") || lower.contains("timed out")
        }
        _ => false,
    }
}

/// Runs a single node probe with optional opening-wave stagger, global semaphore permit, and one
/// retry on timeout.
async fn probe_node_with_retry<K: ProxyKernel>(
    kernel: &K,
    cancel: &tokio_util::sync::CancellationToken,
    semaphore: &Arc<Semaphore>,
    node: &str,
    url: &str,
    timeout: Duration,
    stagger: Duration,
) -> Result<u16, KernelError> {
    if !stagger.is_zero() {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(KernelError::Timeout),
            () = tokio::time::sleep(stagger) => {}
        }
    }

    let mut attempt = 0usize;
    loop {
        let _permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(KernelError::Timeout),
            permit = Arc::clone(semaphore).acquire_owned() => {
                match permit {
                    Ok(permit) => permit,
                    Err(_) => return Err(KernelError::Timeout),
                }
            }
        };
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(KernelError::Timeout),
            res = kernel.test_delay(node, url, timeout) => res,
        };
        drop(_permit);
        match outcome {
            Ok(delay) => return Ok(delay.max(1)),
            Err(err)
                if attempt < MAX_DELAY_TIMEOUT_RETRIES
                    && is_timeout_delay_error(&err)
                    && !cancel.is_cancelled() =>
            {
                attempt += 1;
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(err),
                    () = tokio::time::sleep(DELAY_RETRY_BACKOFF) => {}
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_delay_test<K: ProxyKernel>(
    kernel: Arc<K>,
    tx: tokio::sync::mpsc::UnboundedSender<InternalEvent>,
    cancel: tokio_util::sync::CancellationToken,
    semaphore: Arc<Semaphore>,
    batch: DelayBatchId,
    scope: DelayScope,
    timeout: Duration,
    reply: DelayReply,
) {
    let plan = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            reply.fail(CoreError::ChannelClosed);
            return;
        }
        res = scope.resolve(&*kernel) => match res {
            Ok(plan) => plan,
            Err(err) => {
                reply.fail(err);
                return;
            }
        },
    };
    let targets = plan.targets;
    let nodes = targets.iter().map(|(node, _)| node.clone()).collect();
    let _ = tx.send(InternalEvent::DelayStarted { batch, nodes });

    let mut unsent = Vec::new();
    let mut outcomes = Vec::new();

    // For automatic groups (`URLTest` / `Fallback` / `Smart`), prefer Mihomo's native
    // `GET /group/{group}/delay` endpoint so Mihomo immediately re-evaluates its automatic
    // selection on both single-group and all-groups tests, falling back to per-node probes
    // when the backend returns `Unsupported` or fails for any remaining uncovered nodes.
    let mut covered: HashMap<String, Result<u16, KernelError>> = HashMap::new();
    if !plan.group_delay_targets.is_empty() {
        const MAX_CONCURRENT_GROUP_DELAYS: usize = 4;
        let mut group_probes = stream::iter(plan.group_delay_targets)
            .map(|group_target| {
                let kernel = Arc::clone(&kernel);
                let cancel = cancel.clone();
                async move {
                    let res = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return None,
                        res = kernel.test_group_delay(
                            &group_target.group_name,
                            &group_target.group_url,
                            timeout,
                        ) => res,
                    };
                    Some((group_target, res))
                }
            })
            .buffer_unordered(MAX_CONCURRENT_GROUP_DELAYS);

        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    reply.fail(CoreError::ChannelClosed);
                    return;
                }
                next = group_probes.next() => next,
            };
            let Some(item) = next else {
                break;
            };
            let Some((group_target, group_res)) = item else {
                reply.fail(CoreError::ChannelClosed);
                return;
            };
            match group_res {
                Ok(delay_map) => {
                    for node in group_target.leaf_nodes {
                        match delay_map.get(&node) {
                            Some(&ms) => {
                                covered.insert(node, Ok(ms.max(1)));
                            }
                            None => {
                                covered.entry(node).or_insert(Err(KernelError::Timeout));
                            }
                        }
                    }
                    for (node, ms) in delay_map {
                        if !is_builtin_proxy_name(&node) {
                            covered.insert(node, Ok(ms.max(1)));
                        }
                    }
                }
                Err(KernelError::Unsupported(_)) => {}
                Err(err) if is_timeout_delay_error(&err) => {
                    for node in group_target.leaf_nodes {
                        covered.entry(node).or_insert(Err(KernelError::Timeout));
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        group = %group_target.group_name,
                        error = %err,
                        "group delay endpoint failed; falling back to per-node probes"
                    );
                }
            }
        }
    }

    let mut remaining_targets = Vec::new();
    let mut emitted_nodes = HashSet::new();
    for (node, url) in targets {
        if let Some(outcome) = covered.remove(&node) {
            emitted_nodes.insert(node.clone());
            unsent.push((node.clone(), probe_delay_state(&outcome)));
            outcomes.push((node, outcome));
        } else {
            remaining_targets.push((node, url));
        }
    }
    for (node, outcome) in covered {
        if !is_builtin_proxy_name(&node) && emitted_nodes.insert(node.clone()) {
            unsent.push((node.clone(), probe_delay_state(&outcome)));
            outcomes.push((node, outcome));
        }
    }

    if !remaining_targets.is_empty() {
        if !unsent.is_empty() {
            let measured = std::mem::take(&mut unsent);
            let _ = tx.send(InternalEvent::DelayProgress { batch, measured });
        }
        let is_batch = remaining_targets.len() > 1;
        let mut probes = stream::iter(remaining_targets.into_iter().enumerate())
            .map(|(idx, (node, url))| {
                let kernel = Arc::clone(&kernel);
                let cancel = cancel.clone();
                let semaphore = Arc::clone(&semaphore);
                let stagger = if is_batch && idx < MAX_CONCURRENT_DELAY_TESTS {
                    BATCH_PROBE_STAGGER_STEP.saturating_mul(u32::try_from(idx).unwrap_or(u32::MAX))
                } else {
                    Duration::ZERO
                };
                async move {
                    let outcome = probe_node_with_retry(
                        &*kernel, &cancel, &semaphore, &node, &url, timeout, stagger,
                    )
                    .await;
                    (node, outcome)
                }
            })
            .buffer_unordered(MAX_CONCURRENT_DELAY_TESTS);

        let mut flush = tokio::time::interval(DELAY_PROGRESS_INTERVAL);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        flush.reset();
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    reply.fail(CoreError::ChannelClosed);
                    return;
                }
                _ = flush.tick(), if !unsent.is_empty() => {
                    let measured = std::mem::take(&mut unsent);
                    let _ = tx.send(InternalEvent::DelayProgress { batch, measured });
                }
                next = probes.next() => match next {
                    Some((node, outcome)) => {
                        unsent.push((node.clone(), probe_delay_state(&outcome)));
                        outcomes.push((node, outcome));
                    }
                    None => break,
                },
            }
        }
    }

    let topology = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            reply.fail(CoreError::ChannelClosed);
            return;
        }
        res = kernel.fetch_proxies() => res.ok(),
    };
    let _ = tx.send(InternalEvent::DelayFinished(Box::new(DelayFinished {
        batch,
        topology,
        unsent,
        outcomes,
        reply,
    })));
}

pub(super) fn overlay_cached_delays(
    topology: &mut ProxyTopology,
    delay_cache: &BTreeMap<String, (u16, i64)>,
    session_delay_states: &HashMap<String, (ProxyDelayState, i64)>,
) {
    for (name, node) in &mut topology.nodes {
        let effective = node.effective_delay_state();
        if node.delay_state != effective {
            node.delay_state = effective;
        }
        let kernel_ts = node.delay_tested_at_unix_secs;

        if let Some(&(cached_ms, cached_ts)) = delay_cache.get(name)
            && cached_ms > CLEARED_DELAY_SENTINEL
        {
            let use_cache = match (node.delay_state, kernel_ts) {
                (ProxyDelayState::Untested, _) => true,
                (_, Some(live_ts)) => cached_ts >= live_ts,
                (_, None) => false,
            };
            if use_cache {
                node.set_delay_state(
                    ProxyDelayState::Measured {
                        delay_ms: cached_ms,
                    },
                    (cached_ts > 0).then_some(cached_ts),
                );
            }
        }

        if let Some(&(session_state, session_ts)) = session_delay_states.get(name) {
            let apply_session = match (node.delay_state, node.delay_tested_at_unix_secs) {
                (ProxyDelayState::Untested, _) => true,
                (_, Some(ts)) => session_ts >= ts,
                (ProxyDelayState::Timeout | ProxyDelayState::Error, None) => true,
                (ProxyDelayState::Measured { .. }, None) => false,
            };
            if apply_session {
                node.set_delay_state(session_state, (session_ts > 0).then_some(session_ts));
            }
        }
    }
}

pub(super) fn backfill_dialer_proxies(
    topology: &mut ProxyTopology,
    providers: Option<&[ProxyProviderInfo]>,
    compiled: &super::apply::CompiledDialerProxyMap,
) {
    if compiled.by_node.is_empty() && compiled.by_provider.is_empty() {
        return;
    }
    for (name, node) in &mut topology.nodes {
        if node.dialer_proxy.is_none()
            && let Some(dialer) = compiled.by_node.get(name)
        {
            node.dialer_proxy = Some(dialer.clone());
        }
    }
    if let Some(providers) = providers
        && !compiled.by_provider.is_empty()
    {
        for provider in providers {
            if let Some(dialer) = compiled.by_provider.get(&provider.name) {
                for proxy_name in &provider.proxies {
                    if let Some(node) = topology.nodes.get_mut(proxy_name)
                        && node.dialer_proxy.is_none()
                    {
                        node.dialer_proxy = Some(dialer.clone());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_tests_discard_all_cancels_previous_generation_token_immediately() {
        let root = CancellationToken::new();
        let mut tests = DelayTests::new(root.clone());

        let batch1 = tests.next_batch();
        let tok1 = tests.child_token();
        assert!(!tok1.is_cancelled());
        assert!(tests.start(batch1, vec!["HK-1".into()]));

        tests.discard_all();
        assert!(
            tok1.is_cancelled(),
            "discard_all must immediately cancel in-flight probes from previous generation"
        );
        assert!(!tests.is_live(batch1));
        assert!(tests.in_flight().is_empty());

        let batch2 = tests.next_batch();
        let tok2 = tests.child_token();
        assert!(!tok2.is_cancelled());
        assert!(tests.start(batch2, vec!["SG-1".into()]));

        root.cancel();
        assert!(
            tok2.is_cancelled(),
            "shutdown token cancellation must cascade to active generation token"
        );
    }

    #[test]
    fn overlay_cached_delays_respects_timestamps_v1_sentinel_and_session_failures() {
        use verve_kernel::ProxyNode;

        let make_node = |name: &str, state: ProxyDelayState, ts: Option<i64>| ProxyNode {
            name: name.into(),
            protocol: "vless".into(),
            udp: true,
            latest_delay_ms: state.measured_ms(),
            delay_state: state,
            delay_tested_at_unix_secs: ts,
            dialer_proxy: None,
            alive: true,
        };

        let mut topology = ProxyTopology {
            groups: Vec::new(),
            nodes: BTreeMap::from([
                // Newer kernel measurement (t=200) must NOT be clobbered by older SQLite cache (t=100).
                (
                    "fresh-kernel".into(),
                    make_node(
                        "fresh-kernel",
                        ProxyDelayState::Measured { delay_ms: 40 },
                        Some(200),
                    ),
                ),
                // Untested node after restart overlays valid SQLite cache + timestamp.
                (
                    "cached-after-restart".into(),
                    make_node("cached-after-restart", ProxyDelayState::Untested, None),
                ),
                // Cleared sentinel (0) in SQLite reads back as Untested after restart.
                (
                    "cleared-sentinel".into(),
                    make_node("cleared-sentinel", ProxyDelayState::Untested, None),
                ),
                // Session-local Error state preserved across topology refreshes.
                (
                    "session-error".into(),
                    make_node("session-error", ProxyDelayState::Timeout, Some(150)),
                ),
            ]),
        };

        let sqlite_cache = BTreeMap::from([
            ("fresh-kernel".into(), (999u16, 100i64)),
            ("cached-after-restart".into(), (55u16, 180i64)),
            ("cleared-sentinel".into(), (CLEARED_DELAY_SENTINEL, 190i64)),
            ("session-error".into(), (CLEARED_DELAY_SENTINEL, 210i64)),
        ]);
        let session_failures =
            HashMap::from([("session-error".into(), (ProxyDelayState::Error, 210i64))]);

        overlay_cached_delays(&mut topology, &sqlite_cache, &session_failures);

        assert_eq!(
            topology.nodes["fresh-kernel"].delay_state,
            ProxyDelayState::Measured { delay_ms: 40 }
        );
        assert_eq!(
            topology.nodes["fresh-kernel"].delay_tested_at_unix_secs,
            Some(200)
        );

        assert_eq!(
            topology.nodes["cached-after-restart"].delay_state,
            ProxyDelayState::Measured { delay_ms: 55 }
        );
        assert_eq!(
            topology.nodes["cached-after-restart"].delay_tested_at_unix_secs,
            Some(180)
        );

        assert_eq!(
            topology.nodes["cleared-sentinel"].delay_state,
            ProxyDelayState::Untested
        );
        assert_eq!(topology.nodes["cleared-sentinel"].latest_delay_ms, None);

        assert_eq!(
            topology.nodes["session-error"].delay_state,
            ProxyDelayState::Error
        );
        assert_eq!(
            topology.nodes["session-error"].delay_tested_at_unix_secs,
            Some(210)
        );
    }

    #[test]
    fn backfill_dialer_proxies_prefers_live_kernel_and_fills_from_compiled_yaml() {
        use verve_kernel::ProxyNode;

        let make_node = |name: &str, dialer: Option<&str>| ProxyNode {
            name: name.into(),
            protocol: "vless".into(),
            udp: true,
            latest_delay_ms: None,
            delay_state: ProxyDelayState::Untested,
            delay_tested_at_unix_secs: None,
            dialer_proxy: dialer.map(str::to_owned),
            alive: true,
        };

        let mut topology = ProxyTopology {
            groups: Vec::new(),
            nodes: BTreeMap::from([
                ("live-set".into(), make_node("live-set", Some("Live-Relay"))),
                ("yaml-node".into(), make_node("yaml-node", None)),
                ("provider-node".into(), make_node("provider-node", None)),
            ]),
        };
        let providers = vec![ProxyProviderInfo {
            name: "p-chain".into(),
            vehicle_type: "HTTP".into(),
            proxies: vec!["provider-node".into()],
            updated_at: None,
            subscription_upload: None,
            subscription_download: None,
            subscription_total: None,
            subscription_expire: None,
        }];
        let compiled = super::super::apply::CompiledDialerProxyMap {
            by_node: BTreeMap::from([
                ("live-set".into(), "Yaml-Relay".into()),
                ("yaml-node".into(), "HK-Entry".into()),
            ]),
            by_provider: BTreeMap::from([("p-chain".into(), "SG-Entry".into())]),
        };

        backfill_dialer_proxies(&mut topology, Some(&providers), &compiled);

        assert_eq!(
            topology.nodes["live-set"].dialer_proxy.as_deref(),
            Some("Live-Relay")
        );
        assert_eq!(
            topology.nodes["yaml-node"].dialer_proxy.as_deref(),
            Some("HK-Entry")
        );
        assert_eq!(
            topology.nodes["provider-node"].dialer_proxy.as_deref(),
            Some("SG-Entry")
        );
    }
}
