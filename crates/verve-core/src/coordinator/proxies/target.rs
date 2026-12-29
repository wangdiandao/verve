//! One-off latency probes, with no writes to the regular batch tracker or delay cache.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use verve_kernel::ProxyKernel;

use super::is_timeout_delay_error;
use crate::coordinator::{AppCoordinator, now_unix_secs};
use crate::{CoreError, ProbeTarget, TargetProbeOutcome as Outcome, TargetProbeReport};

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
        let Some(permits) = self.delay_tests.try_acquire_probe() else {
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
            let probe = kernel.test_delay(&node, target.0.as_str(), timeout);
            let outcome = tokio::select! {
                biased;
                () = reply.closed() => return,
                () = cancel.cancelled() => Outcome::Stale,
                result = tokio::time::timeout(timeout, probe) => match result {
                    Err(_) => Outcome::Timeout,
                    Ok(Err(err)) if is_timeout_delay_error(&err) => Outcome::Timeout,
                    Ok(Err(_)) => Outcome::Failed,
                    Ok(Ok(ms)) => Outcome::Measured { delay_ms: ms.max(1) },
                },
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
        let Some(permits) = self.delay_tests.try_acquire_probe() else {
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

fn probe_timeout(timeout: Duration) -> Duration {
    timeout.clamp(
        Duration::from_millis(1),
        Duration::from_millis(verve_config::MAX_DELAY_TEST_TIMEOUT_MS),
    )
}
