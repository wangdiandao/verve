//! Disconnect confirmed connection identities with bounded kernel I/O.
use std::collections::HashMap;
use std::sync::Arc;

use crate::{AppSnapshot, ConnectionSelection, DisconnectReport, SnapshotStore};
use futures_util::{StreamExt, stream};
use verve_kernel::ProxyKernel;

const MAX_IN_FLIGHT: usize = 4;

fn current(snapshot: &AppSnapshot, generation: u64) -> bool {
    snapshot.runtime.kernel_running
        && !snapshot.runtime.kernel_transition.is_busy()
        && snapshot.runtime.kernel_generation == generation
        && snapshot.activity.connection_generation == generation
}

pub(super) async fn run(
    kernel: &impl ProxyKernel,
    store: &SnapshotStore,
    selection: ConnectionSelection,
) -> (ConnectionSelection, DisconnectReport) {
    let ConnectionSelection {
        generation,
        targets,
    } = selection;
    let mut successful = ConnectionSelection {
        generation,
        targets: Default::default(),
    };
    let mut report = DisconnectReport::default();
    enum Outcome {
        Closed((String, u64)),
        Gone,
        Failed,
        Skipped,
    }
    let mut revision = None;
    let mut active = HashMap::new();
    // Reindex only when a fresh frame arrives while earlier requests are in flight.
    let mut requests = stream::iter(targets)
        .map(|target| {
            let snapshot = store.snapshot();
            let frame = &snapshot.activity;
            if revision != Some(frame.connections_rev) {
                active.clear();
                active.extend(
                    frame
                        .connections
                        .iter()
                        .map(|c| (c.id.clone(), c.start_unix_ms)),
                );
                revision = Some(frame.connections_rev);
            }
            let matched = active.get(&target.0) == Some(&target.1);
            let checked_rev = frame.connections_rev;
            async move {
                let latest = store.snapshot();
                if !current(&latest, generation) {
                    return Outcome::Skipped;
                }
                let (id, start) = &target;
                if !matched
                    || (latest.activity.connections_rev != checked_rev
                        && !latest
                            .activity
                            .connections
                            .iter()
                            .any(|c| c.id == *id && c.start_unix_ms == *start))
                {
                    return Outcome::Gone;
                }
                if matches!(id.trim(), "" | "." | "..")
                    || kernel.close_connection(Some(id)).await.is_err()
                {
                    return Outcome::Failed;
                }
                Outcome::Closed(target)
            }
        })
        .buffer_unordered(MAX_IN_FLIGHT);
    while let Some(result) = requests.next().await {
        match result {
            Outcome::Closed(target) => {
                successful.targets.insert(target);
            }
            Outcome::Gone => report.gone += 1,
            Outcome::Failed => report.failed += 1,
            Outcome::Skipped => report.skipped += 1,
        }
    }
    report.disconnected = successful.targets.len();
    (successful, report)
}

pub(super) fn reconcile(store: &SnapshotStore, successful: ConnectionSelection) {
    if successful.targets.is_empty() || !current(&store.snapshot(), successful.generation) {
        return;
    }
    store.publish_activity(|activity| {
        if activity.connection_generation == successful.generation {
            Arc::make_mut(&mut activity.connections).retain(|c| {
                !successful
                    .targets
                    .contains(&(c.id.clone(), c.start_unix_ms))
            });
        }
    });
}
