//! One-off latency probes, with no writes to the regular batch tracker or delay cache.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::try_join_all;
use tokio::{
    sync::oneshot,
    time::{Instant, timeout_at},
};
use verve_kernel::ProxyKernel;

use super::is_timeout_delay_error;
use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::service_probe::{Evidence, Report, Service};
use crate::{
    AppSnapshot, CoreError, ProbeTarget, TargetProbeOutcome as Outcome, TargetProbeReport,
};

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn spawn_target_probe(
        &self,
        node: String,
        target: ProbeTarget,
        timeout: Duration,
        mut reply: oneshot::Sender<Result<TargetProbeReport, CoreError>>,
    ) {
        if reply.is_closed() {
            return;
        }
        let origin = target.0.origin().ascii_serialization();
        let report = |node, outcome| {
            Ok(TargetProbeReport {
                node,
                origin,
                tested_at_unix_secs: now_unix_secs(),
                outcome,
            })
        };
        let snapshot = self.snapshots.snapshot();
        let route = snapshot.proxies.probe_route(&node);
        if !snapshot.runtime.kernel_running
            || snapshot.runtime.kernel_transition.is_busy()
            || route.is_none()
        {
            let _ = reply.send(report(node, Outcome::Unavailable));
            return;
        }
        let Some(permits) = self.delay_tests.try_acquire_probe(1) else {
            let _ = reply.send(report(node, Outcome::Busy));
            return;
        };
        let generation = snapshot.runtime.kernel_generation;
        let profile = snapshot.runtime.active_profile_id.clone();
        let snapshots = Arc::clone(&self.snapshots);
        let kernel = Arc::clone(&self.kernel);
        let cancel = self.delay_tests.child_token();
        let timeout = probe_timeout(timeout);
        tokio::spawn(async move {
            let probe = measure_node(&*kernel, &node, &target, Instant::now() + timeout);
            let outcome = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = cancel.cancelled() => Outcome::Stale,
                result = probe => result,
            };
            let current = snapshots.snapshot();
            let stale = !current.runtime.kernel_running
                || current.runtime.kernel_transition.is_busy()
                || current.runtime.kernel_generation != generation
                || current.runtime.active_profile_id != profile
                || current.proxies.probe_route(&node) != route;
            drop(permits);
            let _ = reply.send(report(node, if stale { Outcome::Stale } else { outcome }));
        });
    }

    pub(super) fn spawn_endpoint_batch(
        &self,
        service: Service,
        node: Option<String>,
        timeout: Duration,
        mut reply: oneshot::Sender<Result<Report, CoreError>>,
    ) {
        if reply.is_closed() {
            return;
        }
        let hosts = service.hosts();
        let uniform = move |value| vec![value; hosts.len()];
        let report = |node, results| {
            Ok(Report {
                tested_at_unix_secs: now_unix_secs(),
                node,
                results,
            })
        };
        let initial = self.snapshots.snapshot();
        if let Some(name) = node.as_deref()
            && (!initial.runtime.kernel_running
                || initial.runtime.kernel_transition.is_busy()
                || initial.proxies.probe_route(name).is_none())
        {
            let _ = reply.send(report(node, uniform(Evidence::Node(Outcome::Unavailable))));
            return;
        }
        let Some(permits) = self.delay_tests.try_acquire_probe(hosts.len() as u32) else {
            let _ = reply.send(report(node, uniform(Evidence::Busy)));
            return;
        };
        let snapshots = Arc::clone(&self.snapshots);
        let kernel = Arc::clone(&self.kernel);
        let cancel = self.delay_tests.child_token();
        let shutdown = self.shutdown_token.child_token();
        let deadline = Instant::now() + probe_timeout(timeout);
        tokio::spawn(async move {
            let attempts = hosts
                .iter()
                .map(|host| measure_endpoint(&*kernel, host, node.as_deref(), deadline));
            // Poll every endpoint in this task so cancellation drops every socket together.
            let results = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = shutdown.cancelled() => return,
                () = cancel.cancelled() => Ok(uniform(Evidence::Stale)),
                results = try_join_all(attempts) => results,
            };
            let result = results.and_then(|results| {
                let current = snapshots.snapshot();
                let stale = route_changed(&initial, &current, node.as_deref());
                report(
                    node,
                    if stale {
                        uniform(Evidence::Stale)
                    } else {
                        results
                    },
                )
            });
            drop(permits);
            let _ = reply.send(result);
        });
    }

    pub(super) fn spawn_system_probe(
        &self,
        target: ProbeTarget,
        timeout: Duration,
        mut reply: oneshot::Sender<Result<crate::SystemProbeReport, CoreError>>,
    ) {
        use crate::SystemProbeReport;
        if reply.is_closed() {
            return;
        }
        let Some(permits) = self.delay_tests.try_acquire_probe(1) else {
            let _ = reply.send(Ok(SystemProbeReport::Busy));
            return;
        };
        let cancel = self.delay_tests.child_token();
        let shutdown = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = shutdown.cancelled() => return,
                () = cancel.cancelled() => SystemProbeReport::Cancelled,
                report = crate::system_probe::diagnose(target, probe_timeout(timeout)) => report,
            };
            drop(permits);
            let _ = reply.send(Ok(result));
        });
    }
}

fn route_changed(before: &AppSnapshot, after: &AppSnapshot, node: Option<&str>) -> bool {
    let (a, b) = (&before.runtime, &after.runtime);
    if a.kernel_generation != b.kernel_generation
        || a.active_profile_id != b.active_profile_id
        || a.kernel_running != b.kernel_running
        || b.kernel_transition.is_busy()
    {
        return true;
    }
    if let Some(name) = node {
        return before.proxies.probe_route(name) != after.proxies.probe_route(name);
    }
    // System sockets can be routed through TUN. Ignore routine latency updates.
    a.tun_enabled != b.tun_enabled
        || (a.tun_enabled
            && (a.proxy_mode != b.proxy_mode
                || before
                    .proxies
                    .groups
                    .iter()
                    .map(|g| (&g.name, &g.now))
                    .ne(after.proxies.groups.iter().map(|g| (&g.name, &g.now)))))
}

async fn measure_endpoint<K: ProxyKernel>(
    kernel: &K,
    host: &str,
    node: Option<&str>,
    deadline: Instant,
) -> Result<Evidence, CoreError> {
    let target = ProbeTarget::parse(&format!("https://{host}/"))?;
    Ok(match node {
        Some(name) => Evidence::Node(measure_node(kernel, name, &target, deadline).await),
        None => {
            let (stages, status) = crate::system_probe::measure_until(&target, deadline).await;
            Evidence::System { stages, status }
        }
    })
}

async fn measure_node<K: ProxyKernel>(
    kernel: &K,
    node: &str,
    target: &ProbeTarget,
    deadline: Instant,
) -> Outcome {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Outcome::Timeout;
    }
    let probe = kernel.test_delay(node, target.0.as_str(), remaining);
    match timeout_at(deadline, probe).await {
        Err(_) => Outcome::Timeout,
        Ok(Err(err)) if is_timeout_delay_error(&err) => Outcome::Timeout,
        Ok(Err(_)) => Outcome::Failed,
        Ok(Ok(ms)) => Outcome::Measured {
            delay_ms: ms.max(1),
        },
    }
}

fn probe_timeout(timeout: Duration) -> Duration {
    timeout.clamp(
        Duration::from_millis(1),
        Duration::from_millis(verve_config::MAX_DELAY_TEST_TIMEOUT_MS),
    )
}
